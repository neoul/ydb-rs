//! The hub and its peers over real sockets (docs/ipc-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreInfo, DatastoreSpec, Edit, EditOptions, Error, Handle, HubOptions, HubServer,
    Incoming, Insert, Layer, Library, LibraryDatastore, LibraryModule, LibrarySchema, ModuleText,
    Node, OnLost, Path, Peer, PeerOptions, PersistThread, Registration, SchemaSet, SchemaSpec,
};

static N: AtomicUsize = AtomicUsize::new(0);

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start(mut opts: HubOptions) -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-hub-test-{}-{n}", std::process::id());
        opts.id = "hub-test".into();
        let mut server = HubServer::new(opts).unwrap();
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

mod support;
use support::{own, with_owner};

fn code(e: Error) -> String {
    match e {
        Error::Remote { code, .. } => code,
        other => panic!("not a remote error: {other}"),
    }
}

fn wait_for(p: &mut Peer, mut want: impl FnMut(&Incoming) -> bool) -> Incoming {
    for _ in 0..50 {
        for i in p.poll(Duration::from_millis(100)).unwrap() {
            if want(&i) {
                return i;
            }
        }
    }
    panic!("nothing arrived");
}

#[test]
fn a_peer_gets_an_id_and_sees_the_datastores() {
    let hub = Hub::start(HubOptions::default());
    let p = hub.peer("fan");
    assert!(p.id().starts_with("fan."));
    assert_eq!(p.hub_id(), "hub-test");
    assert_eq!(
        p.datastores(),
        [DatastoreInfo {
            name: "main".into(),
            schema: None,
            content: "all".into(),
            config_from: None,
            message_defaults: "keep".into(),
            commit_to: None,
        }]
    );
    assert_eq!(p.lease(), Duration::from_millis(10_000));
}

#[test]
fn connecting_to_nothing_fails() {
    let r = Peer::connect("unix-abstract://ydb-no-such-hub", PeerOptions::new("x"));
    assert!(r.is_err());
    assert!(Peer::connect("nonsense", PeerOptions::new("x")).is_err());
}

#[test]
fn a_peer_with_a_bad_name_is_refused_by_the_hub() {
    let hub = Hub::start(HubOptions::default());
    let e = Peer::connect(&hub.addr, PeerOptions::new(""))
        .err()
        .unwrap();
    assert_eq!(code(e), "bad_hello");
}

#[test]
fn state_flows_from_the_owner_to_subscribers_and_snapshots() {
    let hub = Hub::start(HubOptions::default());
    let mut fan = hub.peer("fan");
    let mut ui = hub.peer("ui");
    fan.register("main", "/system/fan", Registration::owner(0))
        .unwrap();
    fan.merge("main", "/system/fan", "speed: 10\nmode: auto\n", false)
        .unwrap();

    // a snapshot of what is there now
    let y = ui.get("main", "/system/fan").unwrap().yaml.unwrap();
    assert!(y.contains("speed: 10"), "{y}");
    assert_eq!(ui.get("main", "/system/led").unwrap().yaml, None);

    // a subscription gets the content, Synced, then changes
    let sub = ui
        .register("main", "/system/**", Registration::subscriber())
        .unwrap();
    wait_for(
        &mut ui,
        |i| matches!(i, Incoming::Synced { reg: s } if *s == sub),
    );
    fan.merge("main", "/system/fan", "speed: 20", false)
        .unwrap();
    let got = wait_for(&mut ui, |i| matches!(i, Incoming::Change { .. }));
    match got {
        Incoming::Change {
            path,
            yaml: Some(y),
            ..
        } => {
            assert_eq!(path, "/system/fan");
            assert!(y.contains("speed: 20"), "{y}");
        }
        other => panic!("{other:?}"),
    }
    fan.delete("main", "/system/fan").unwrap();
    wait_for(&mut ui, |i| {
        matches!(i, Incoming::Change { yaml: None, .. })
    });
    ui.unregister(sub).unwrap();
}

#[test]
fn a_write_that_the_owner_refuses_and_a_write_to_an_unknown_datastore_fail_with_codes() {
    let hub = Hub::start(HubOptions::default());
    let mut fan = hub.peer("fan");
    let mut other = hub.peer("other");
    own(&mut fan, "main", "/fan", Registration::owner(0));
    // the owner gets the write of another peer as `apply`
    let refused = with_owner(&mut fan, false, || {
        other.merge("main", "/fan", "x: 1", false)
    });
    assert_eq!(code(refused.unwrap_err()), "denied");
    assert_eq!(other.get("main", "/fan").unwrap().yaml, None);
    with_owner(&mut fan, true, || {
        other.merge("main", "/fan", "x: 1", false)
    })
    .unwrap();
    assert_eq!(
        other.get("main", "/fan/x").unwrap().yaml.unwrap().trim(),
        "1"
    );
    assert_eq!(
        code(fan.merge("nope", "/fan", "x: 1", false).unwrap_err()),
        "bad_value"
    );
    assert_eq!(
        code(
            fan.register("main", "fan", Registration::owner(0))
                .unwrap_err()
        ),
        "bad_value"
    );
    assert!(matches!(
        fan.merge("main", "/fan", "[unclosed", false),
        Err(Error::Yaml(_))
    ));
}

#[test]
fn a_request_reaches_the_owner_and_its_answer_comes_back() {
    let hub = Hub::start(HubOptions::default());
    let mut fan = hub.peer("fan");
    let mut ui = hub.peer("ui");
    fan.register(
        "main",
        "/fan",
        Registration {
            handles: vec![Handle::Call],
            ..Registration::owner(0)
        },
    )
    .unwrap();
    let t = std::thread::spawn(move || {
        let Incoming::Call(r) = wait_for(&mut fan, |i| matches!(i, Incoming::Call(_))) else {
            unreachable!()
        };
        assert_eq!(r.path, "/fan/reset");
        assert!(r.payload.as_deref().unwrap().contains("hard"));
        fan.respond(&r, Some("state: reset")).unwrap();
        // a second request is refused by the owner
        let Incoming::Call(r) = wait_for(&mut fan, |i| matches!(i, Incoming::Call(_))) else {
            unreachable!()
        };
        fan.respond_error(&r, "denied", "not now").unwrap();
        fan
    });
    let a = ui
        .call(
            "main",
            "/fan/reset",
            Some("kind: hard"),
            Duration::from_secs(5),
        )
        .unwrap()
        .unwrap();
    assert!(a.contains("state: reset"), "{a}");
    let e = ui
        .call("main", "/fan/reset", None, Duration::from_secs(5))
        .unwrap_err();
    assert_eq!(code(e), "denied");
    t.join().unwrap();
}

#[test]
fn requests_without_an_owner_or_with_a_bad_timeout_fail() {
    let hub = Hub::start(HubOptions::default());
    let mut ui = hub.peer("ui");
    let e = ui
        .call("main", "/nobody", None, Duration::from_secs(1))
        .unwrap_err();
    assert_eq!(code(e), "no_owner");
    let e = ui
        .call("main", "/nobody", None, Duration::from_secs(3600))
        .unwrap_err();
    assert_eq!(code(e), "bad_value");
}

#[test]
fn a_request_that_is_not_answered_times_out_and_a_lost_owner_is_reported() {
    let hub = Hub::start(HubOptions::default());
    let mut fan = hub.peer("fan");
    let mut ui = hub.peer("ui");
    let calls = Registration {
        handles: vec![Handle::Call],
        ..Registration::owner(0)
    };
    own(&mut fan, "main", "/fan", calls);
    let e = ui
        .call("main", "/fan", None, Duration::from_millis(200))
        .unwrap_err();
    assert_eq!(code(e), "timeout");
    // the owner sees the request and then the cancel
    let got = fan.poll(Duration::from_millis(200)).unwrap();
    assert!(got.iter().any(|i| matches!(i, Incoming::Call(_))));
    // an owner that disappears while a request is pending
    let t = std::thread::spawn(move || {
        let _ = wait_for(&mut fan, |i| matches!(i, Incoming::Call(_)));
        drop(fan);
    });
    let e = ui
        .call("main", "/fan", None, Duration::from_secs(5))
        .unwrap_err();
    assert_eq!(code(e), "owner_lost");
    t.join().unwrap();
}

#[test]
fn a_lost_provider_leaves_stale_data_and_subscribers_are_told() {
    let hub = Hub::start(HubOptions::default());
    let mut fan = hub.peer("fan");
    let mut ui = hub.peer("ui");
    fan.register("main", "/fan", Registration::owner(0))
        .unwrap();
    fan.merge("main", "/fan", "speed: 1", false).unwrap();
    let sub = ui
        .register("main", "/**", Registration::subscriber())
        .unwrap();
    wait_for(
        &mut ui,
        |i| matches!(i, Incoming::Synced { reg: s } if *s == sub),
    );
    drop(fan);
    let i = wait_for(&mut ui, |i| matches!(i, Incoming::Stale { .. }));
    assert!(matches!(i, Incoming::Stale { path, .. } if path == "/fan"));
    let c = ui.get("main", "/fan").unwrap();
    assert!(c.yaml.unwrap().contains("speed: 1"));
    assert_eq!(c.stale, ["/fan"]);
    // a peer that subscribes now learns it too
    let late = ui
        .register("main", "/fan", Registration::subscriber())
        .unwrap();
    wait_for(
        &mut ui,
        |i| matches!(i, Incoming::Stale { reg: sub, path } if *sub == late && path == "/fan"),
    );
    assert_eq!(code(ui.get("nope", "/fan").unwrap_err()), "bad_value");
    assert_eq!(code(ui.get("main", "/*").unwrap_err()), "bad_value");
}

#[test]
fn peers_are_found_by_name_with_what_the_transport_knows() {
    let hub = Hub::start(HubOptions::default());
    let mut a = hub.peer("fan");
    let b = hub.peer("fan");
    let _c = hub.peer("led");
    let found = a.list_peers(Some("fan")).unwrap();
    assert_eq!(found.len(), 2);
    assert!(found.iter().any(|p| p.id == b.id()));
    let me = found.iter().find(|p| p.id == a.id()).unwrap();
    assert_eq!(me.transport, "unix-abstract");
    assert!(me
        .info
        .iter()
        .any(|(k, v)| k == "pid" && *v == std::process::id().to_string()));
    assert_eq!(a.list_peers(None).unwrap().len(), 3);
    assert!(a.list_peers(Some("nobody")).unwrap().is_empty());
}

#[test]
fn the_list_of_peers_has_the_registrations_of_each_peer() {
    let hub = Hub::start(HubOptions::default());
    let mut a = hub.peer("fan");
    let mut ui = hub.peer("ui");
    let mut owner = Registration::owner(5);
    owner.handles = vec![Handle::Call];
    let own = a.register("main", "/fan", owner).unwrap();
    let mut subscriber = Registration::subscriber();
    subscriber.initial = false;
    let sub = a.register("main", "/led/**", subscriber).unwrap();
    let found = ui.list_peers(Some("fan")).unwrap();
    let regs = &found[0].registrations;
    assert_eq!(regs.len(), 2, "{regs:?}");
    let r = regs.iter().find(|r| r.reg == own).unwrap();
    assert_eq!(
        (r.datastore.as_str(), &r.paths),
        ("main", &vec!["/fan".to_string()])
    );
    // an owner keeps the data of its path, so it is a subscriber for the hub too
    assert!(r.owner && r.subscriber);
    assert_eq!((&r.handles, r.priority), (&vec![Handle::Call], 5));
    let r = regs.iter().find(|r| r.reg == sub).unwrap();
    assert_eq!(r.paths, ["/led/**"]);
    assert!(r.subscriber && !r.owner && r.handles.is_empty());
    // a peer without a registration has none
    let me = ui.list_peers(Some("ui")).unwrap();
    assert!(me[0].registrations.is_empty());
}

#[test]
fn a_peer_that_is_silent_is_dropped_after_its_lease() {
    let hub = Hub::start(HubOptions {
        lease_min_ms: 100,
        lease_default_ms: 300,
        lease_max_ms: 1000,
        heartbeat_ms: 100,
        ..HubOptions::default()
    });
    let mut watcher = hub.peer("watcher");
    let mut quiet = hub.peer("quiet");
    // `watcher` keeps polling (so it pings); `quiet` does not
    let mut gone = false;
    for _ in 0..30 {
        let peers = watcher.list_peers(None).unwrap();
        if peers.iter().all(|p| p.id != quiet.id()) {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(gone, "the hub should have dropped the silent peer");
    assert!(quiet.poll(Duration::from_millis(300)).is_err());
}

#[test]
fn a_polling_peer_stays_connected_beyond_its_lease() {
    let hub = Hub::start(HubOptions {
        lease_min_ms: 100,
        lease_default_ms: 300,
        lease_max_ms: 1000,
        heartbeat_ms: 100,
        ..HubOptions::default()
    });
    let mut p = hub.peer("alive");
    for _ in 0..8 {
        p.poll(Duration::from_millis(100)).unwrap();
    }
    assert_eq!(p.list_peers(None).unwrap().len(), 1);
}

#[test]
fn a_hub_refuses_bad_settings() {
    let bad = |f: fn(&mut HubOptions)| {
        let mut o = HubOptions::default();
        f(&mut o);
        assert!(HubServer::new(o).is_err());
    };
    bad(|o| o.lease_min_ms = 0);
    bad(|o| o.lease_min_ms = 70_000);
    bad(|o| o.lease_default_ms = 100);
    bad(|o| o.heartbeat_ms = 0);
    bad(|o| o.max_frame = 10);
    bad(|o| {
        o.datastores = vec![DatastoreSpec {
            schema: Some("device".into()),
            ..DatastoreSpec::new("a")
        }]
    });
    bad(|o| o.datastores = vec![DatastoreSpec::new("a"), DatastoreSpec::new("a")]);
    assert!(HubServer::new(HubOptions::default()).is_ok());
}

#[test]
fn a_hub_listens_on_tcp_too() {
    let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let mut server = HubServer::new(HubOptions::default()).unwrap();
    let addr = format!("tcp://127.0.0.1:{port}");
    server.listen(&addr).unwrap();
    assert!(server.listen(&addr).is_err(), "the port is taken");
    let stop = Arc::new(AtomicBool::new(false));
    let s2 = stop.clone();
    let t = std::thread::spawn(move || server.run(&s2).unwrap());
    let mut p = Peer::connect(&addr, PeerOptions::new("remote")).unwrap();
    let me = &p.list_peers(None).unwrap()[0];
    assert_eq!(me.transport, "tcp");
    assert!(
        me.info.iter().all(|(k, _)| k != "pid"),
        "no credentials over TCP"
    );
    stop.store(true, Ordering::SeqCst);
    t.join().unwrap();
}

#[test]
fn a_peer_makes_several_changes_at_once_or_none() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    p.register("main", "/a", Registration::owner(0)).unwrap();
    p.merge("main", "/a", "x: 1", false).unwrap();
    let edits = [Edit::create("/a/y", "2"), Edit::delete("/a/x")];
    p.edit("main", &edits, false).unwrap();
    let after = p.get("main", "/a").unwrap().yaml.unwrap();
    assert!(after.contains('y') && !after.contains('x'), "{after}");

    // `create` of what is there refuses the whole edit
    let edits = [Edit::merge("/a/z", "3"), Edit::create("/a/y", "4")];
    assert_eq!(code(p.edit("main", &edits, false).unwrap_err()), "exists");
    assert_eq!(p.get("main", "/a").unwrap().yaml.unwrap(), after);
    // so does `delete` of what is not there
    assert_eq!(code(p.delete("main", "/a/none").unwrap_err()), "missing");

    // a datastore without a schema has no `insert`
    let insert = [Edit::merge("/a/z", "3").with_insert(Insert::First)];
    assert!(matches!(
        p.edit("main", &insert, false),
        Err(Error::InvalidValue(_))
    ));
    // `none` changes nothing, and the node must exist (RFC 6241 §7.2)
    p.edit("main", &[Edit::none("/a")], false).unwrap();
    assert_eq!(p.get("main", "/a").unwrap().yaml.unwrap(), after);
    let edits = [Edit::merge("/a/z", "3"), Edit::none("/a/nothing")];
    assert_eq!(code(p.edit("main", &edits, false).unwrap_err()), "missing");
    assert_eq!(p.get("main", "/a/z").unwrap().yaml, None);
}

#[test]
fn a_peer_edits_with_the_datastore_before_the_edit() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    own(&mut p, "main", "/a", Registration::owner(0));
    p.merge("main", "/a", "x: 1\nb: {c: 1, d: 2}", false)
        .unwrap();
    let edits = [
        Edit::replace("/a", "z: 3"),
        Edit::delete("/a/x"),
        Edit::merge("/a/b", "c: 5"),
    ];
    // one after the other, the `delete` finds no node
    let plain = EditOptions::default();
    assert_eq!(
        code(p.edit_with("main", &edits, &plain).unwrap_err()),
        "missing"
    );
    // with `before`, each edit sees the datastore before the edit (RFC 6241 §7.2)
    let before = EditOptions {
        before: true,
        ..EditOptions::default()
    };
    p.edit_with("main", &edits, &before).unwrap();
    let after = p.get("main", "/a").unwrap();
    let yaml = after.yaml.unwrap();
    assert!(yaml.contains("z: 3") && yaml.contains("d: 2"), "{yaml}");
    assert!(!yaml.contains("x:"), "{yaml}");
    // `if_version` and `ignore` work as in `edit_if`
    let stale = EditOptions {
        if_version: Some("0-0".into()),
        ..before.clone()
    };
    let edits = [Edit::merge("/a/z", "4")];
    let error = p.edit_with("main", &edits, &stale).unwrap_err();
    assert_eq!(code(error), "version_mismatch");
    let now = EditOptions {
        if_version: Some(after.version),
        ..before
    };
    p.edit_with("main", &edits, &now).unwrap();
    let mut other = hub.peer("other");
    let ignore = EditOptions {
        ignore: true,
        ..EditOptions::default()
    };
    // the owner gets the write of another peer, also with `ignore`
    let refused = with_owner(&mut p, false, || {
        other.edit_with("main", &[Edit::merge("/a/z", "5")], &ignore)
    });
    assert_eq!(code(refused.unwrap_err()), "denied");
    assert_eq!(p.get("main", "/a/z").unwrap().yaml.unwrap().trim(), "4");
}

#[test]
fn delete_needs_a_node_and_remove_does_not() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    own(&mut p, "main", "/a", Registration::owner(0));
    p.merge("main", "/a", "x: 1\ny: 2", false).unwrap();
    p.remove("main", "/a/x").unwrap();
    assert_eq!(p.get("main", "/a/x").unwrap().yaml, None);
    p.remove("main", "/a/x").unwrap();
    assert_eq!(code(p.delete("main", "/a/x").unwrap_err()), "missing");
    p.delete("main", "/a/y").unwrap();
    // the owner refuses the removal of another peer
    let mut other = hub.peer("other");
    let refused = with_owner(&mut p, false, || other.remove("main", "/a"));
    assert_eq!(code(refused.unwrap_err()), "denied");
}

#[test]
fn a_lock_keeps_other_peers_from_writing_an_any_datastore() {
    let hub = Hub::start(HubOptions {
        datastores: vec![DatastoreSpec::new("running")],
        ..HubOptions::default()
    });
    let (mut a, mut b) = (hub.peer("a"), hub.peer("b"));
    b.merge("running", "/x", "1", false).unwrap();
    a.lock("running").unwrap();
    assert_eq!(code(b.lock("running").unwrap_err()), "lock_denied");
    assert_eq!(code(b.unlock("running").unwrap_err()), "lock_denied");
    let refused = b.merge("running", "/x", "2", false).unwrap_err();
    assert_eq!(code(refused), "in_use");
    a.merge("running", "/x", "3", false).unwrap();
    a.unlock("running").unwrap();
    b.merge("running", "/x", "4", false).unwrap();
    // a holder that goes away frees the lock
    a.lock("running").unwrap();
    drop(a);
    for tries in 0.. {
        match b.lock("running") {
            Ok(()) => break,
            Err(e) => assert!(tries < 100, "{e}"),
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

const MODULE: &str = "module t { namespace urn:t; prefix t;
  container sys { leaf level { type uint8; } leaf peer { type leafref { path '../level'; } } } }";

#[test]
fn a_datastore_with_a_schema_refuses_what_the_modules_do_not_permit() {
    let dir = std::env::temp_dir().join(format!("ydb-hub-peer-schema-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("t.yang");
    std::fs::write(&file, MODULE).unwrap();
    let schema = |files| SchemaSpec {
        name: "device".into(),
        files,
        search: vec![],
    };
    let datastore = |schema: &str, validate: Option<&str>| DatastoreSpec {
        schema: Some(schema.into()),
        validate: validate.map(str::to_owned),
        ..DatastoreSpec::new("running")
    };
    let options = |s, d| HubOptions {
        schemas: s,
        datastores: vec![d],
        ..HubOptions::default()
    };
    // settings that cannot work
    let good = || vec![schema(vec![file.clone()])];
    for bad in [
        options(good(), datastore("other", None)),
        options(good(), datastore("device", Some("some"))),
        options(
            good(),
            DatastoreSpec {
                validate: Some("full".into()),
                ..DatastoreSpec::new("running")
            },
        ),
        options(
            vec![schema(vec![dir.join("no.yang")])],
            datastore("device", None),
        ),
        options([good(), good()].concat(), datastore("device", None)),
    ] {
        assert!(HubServer::new(bad).is_err());
    }
    let hub = Hub::start(options(good(), datastore("device", None)));
    std::fs::remove_dir_all(&dir).unwrap();
    let mut p = hub.peer("p");
    assert_eq!(p.datastores()[0].schema.as_deref(), Some("device"));
    p.merge("running", "/sys/level", "3", false).unwrap();
    for (path, value) in [("/sys/level", "x"), ("/sys/none", "1"), ("/sys/peer", "4")] {
        let e = p.merge("running", path, value, false).unwrap_err();
        assert_eq!(code(e), "invalid", "{path}");
    }
    // what the hub says as data (docs/errors.md)
    let e = p.merge("running", "/sys/level", "x", false).unwrap_err();
    assert_eq!(e.error_tag(), "invalid-value", "{e:?}");
    assert_eq!(e.error_app_tag(), None);
    assert_eq!(e.error_path().as_deref(), Some("/sys/level"), "{e:?}");
    p.merge("running", "/sys/peer", "3", false).unwrap();
}

const PAIR_MODULE: &str = r#"
module pair {
  namespace "urn:pair";
  prefix p;
  container ports {
    list port {
      key name;
      leaf name { type string; }
      leaf mtu { type uint16; }
      leaf rx { type uint32; config false; }
    }
  }
}
"#;

fn pair_options(name: &str, datastores: Vec<DatastoreSpec>) -> HubOptions {
    let dir = std::env::temp_dir().join(format!("ydb-pair-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pair.yang");
    std::fs::write(&file, PAIR_MODULE).unwrap();
    HubOptions {
        schemas: vec![SchemaSpec {
            name: "sys".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores,
        ..HubOptions::default()
    }
}

fn with_schema(name: &str, spec: DatastoreSpec) -> DatastoreSpec {
    DatastoreSpec {
        name: name.into(),
        schema: Some("sys".into()),
        ..spec
    }
}

fn two_datastores() -> Vec<DatastoreSpec> {
    let running = DatastoreSpec {
        content: Some("config".into()),
        ..with_schema("running", DatastoreSpec::new("running"))
    };
    let operational = DatastoreSpec {
        config_from: Some("running".into()),
        ..with_schema("operational", DatastoreSpec::new("operational"))
    };
    vec![running, operational]
}

/// What a feature program does, for either arrangement: read the configuration, write the
/// value in use and the state.
fn apply_and_report(program: &mut Peer, datastore: &str) -> String {
    let config = program.config_datastore(datastore).unwrap().to_owned();
    let mtu = program.get(&config, "/ports/port[name=e0]/mtu").unwrap();
    let mtu = mtu.yaml.unwrap().trim().to_owned();
    let applied = format!("{{port: [{{name: e0, mtu: {mtu}, rx: 7}}]}}");
    program.merge(datastore, "/ports", &applied, false).unwrap();
    program
        .get(datastore, "/ports/port[name=e0]/rx")
        .unwrap()
        .yaml
        .unwrap()
}

#[test]
fn one_program_works_with_one_datastore_and_with_two() {
    let one = vec![with_schema("main", DatastoreSpec::new("main"))];
    for (n, (datastores, config, work)) in [
        (one, "main", "main"),
        (two_datastores(), "running", "operational"),
    ]
    .into_iter()
    .enumerate()
    {
        let hub = Hub::start(pair_options(&format!("both{n}"), datastores));
        let mut ui = hub.peer("ui");
        let mut program = hub.peer("portd");
        assert_eq!(program.config_datastore(work), Some(config));
        assert_eq!(program.config_datastore("nowhere"), None);
        // the configuration is there before the program applies it
        program
            .register(work, "/ports", Registration::owner(0))
            .unwrap();
        if config == work {
            program
                .merge(work, "/ports", "{port: [{name: e0, mtu: 1500}]}", false)
                .unwrap();
        } else {
            ui.merge(config, "/ports", "{port: [{name: e0, mtu: 1500}]}", false)
                .unwrap();
        }
        assert_eq!(apply_and_report(&mut program, work).trim(), "7");
    }
}

#[test]
fn a_configuration_datastore_refuses_state() {
    let hub = Hub::start(pair_options("state", two_datastores()));
    let mut ui = hub.peer("ui");
    ui.merge(
        "running",
        "/ports",
        "{port: [{name: e0, mtu: 1500}]}",
        false,
    )
    .unwrap();
    // the whole edit fails
    let edits = [
        Edit::merge("/ports/port[name=e0]/mtu", "9000"),
        Edit::merge("/ports", "{port: [{name: e1, rx: 1}]}"),
    ];
    let e = ui.edit("running", &edits, false).unwrap_err();
    assert_eq!(
        (e.layer(), e.code(), e.error_tag()),
        (Layer::Schema, "invalid", "unknown-element"),
        "{e}"
    );
    assert_eq!(e.error_path().as_deref(), Some("/ports/port[name=e1]/rx"));
    let mtu = ui.get("running", "/ports/port[name=e0]/mtu").unwrap();
    assert_eq!(mtu.yaml.unwrap().trim(), "1500");
    let e = ui
        .merge("running", "/ports/port[name=e0]/rx", "1", false)
        .unwrap_err();
    assert_eq!(e.error_tag(), "unknown-element", "{e}");
    let info: Vec<_> = hub.peer("x").datastores().to_vec();
    assert_eq!(
        (info[0].content.as_str(), info[0].config_from.as_deref()),
        ("config", None)
    );
    assert_eq!(
        (info[1].content.as_str(), info[1].config_from.as_deref()),
        ("all", Some("running"))
    );
}

#[test]
fn settings_of_a_pair_that_cannot_work_stop_the_hub() {
    let change = |f: fn(&mut Vec<DatastoreSpec>)| {
        let mut d = two_datastores();
        f(&mut d);
        match HubServer::new(pair_options("bad", d)) {
            Ok(_) => panic!("the hub started"),
            Err(e) => e.to_string(),
        }
    };
    for (bad, why) in [
        (
            change(|d| d[0].content = Some("state".into())),
            "`all` or `config`",
        ),
        (change(|d| d[0].schema = None), "needs a schema"),
        (
            change(|d| d[1].config_from = Some("nowhere".into())),
            "no datastore",
        ),
        (
            change(|d| d[1].config_from = Some("operational".into())),
            "itself",
        ),
        (change(|d| d[0].content = None), "needs `content=config`"),
        (change(|d| d[1].schema = None), "same schema"),
    ] {
        assert!(bad.contains(why), "{why}: {bad}");
    }
    assert!(HubServer::new(pair_options("good", two_datastores())).is_ok());
}

#[test]
fn saved_state_stops_a_datastore_that_now_takes_configuration_only() {
    let dir = std::env::temp_dir().join(format!("ydb-pair-saved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let saved = |content: Option<&str>| DatastoreSpec {
        persist: Some(dir.clone()),
        content: content.map(str::to_owned),
        ..with_schema("running", DatastoreSpec::new("running"))
    };
    {
        let hub = Hub::start(pair_options("saved", vec![saved(None)]));
        // only its owner writes state
        let mut ports = hub.peer("ports");
        ports
            .register("running", "/ports", Registration::owner(0))
            .unwrap();
        ports
            .merge("running", "/ports", "{port: [{name: e0, rx: 3}]}", false)
            .unwrap();
    }
    let e = match HubServer::new(pair_options("saved", vec![saved(Some("config"))])) {
        Ok(_) => panic!("the hub started"),
        Err(e) => e.to_string(),
    };
    assert!(e.contains("config false"), "{e}");
    assert!(HubServer::new(pair_options("saved", vec![saved(None)])).is_ok());
    std::fs::remove_dir_all(dir).unwrap();
}

const DEFAULTS_MODULE: &str = r#"
module def {
  yang-version 1.1;
  namespace "urn:def";
  prefix d;
  typedef percent { type uint8; default 50; }
  grouping at { container at { leaf unit { type string; default s; } } }
  container svc {
    action reset {
      input {
        leaf delay { type uint8; }
        leaf force { type boolean; default false; }
        leaf load { type percent; }
        uses at;
        leaf-list tag { type string; default a; default b; }
        list step {
          key n;
          leaf n { type uint8; }
          leaf ms { type uint16; default 10; }
        }
        choice how {
          default soft;
          case soft { leaf grace { type uint8; default 3; } }
          case hard { leaf power { type boolean; } leaf wipe { type boolean; default true; } }
        }
        leaf why { when "../force = 'true'"; type string; default forced; }
        container extra { presence "p"; leaf x { type string; default y; } }
      }
      output { leaf code { type uint8; default 0; } }
    }
    notification done { leaf ok { type boolean; default true; } }
  }
}
"#;

fn defaults_options(name: &str, message_defaults: Option<&str>) -> HubOptions {
    let dir = std::env::temp_dir().join(format!("ydb-def-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("def.yang");
    std::fs::write(&file, DEFAULTS_MODULE).unwrap();
    HubOptions {
        schemas: vec![SchemaSpec {
            name: "def".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores: vec![DatastoreSpec {
            schema: Some("def".into()),
            message_defaults: message_defaults.map(str::to_owned),
            ..DatastoreSpec::new("main")
        }],
        ..HubOptions::default()
    }
}

/// The input, the reply and the event that the other side gets.
fn messages_with(hub: &Hub, input: Option<&str>) -> (Option<String>, Option<String>, String) {
    let mut owner = hub.peer("svc");
    let mut ui = hub.peer("ui");
    owner
        .register(
            "main",
            "/svc",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            },
        )
        .unwrap();
    ui.register(
        "main",
        "/svc/**",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    let t = std::thread::spawn(move || {
        let Incoming::Call(r) = wait_for(&mut owner, |i| matches!(i, Incoming::Call(_))) else {
            unreachable!()
        };
        owner.respond(&r, None).unwrap();
        owner.event("main", "/svc/done", "{}").unwrap();
        r.payload
    });
    let reply = ui
        .call("main", "/svc/reset", input, Duration::from_secs(5))
        .unwrap();
    let Incoming::Event { yaml, .. } = wait_for(&mut ui, |i| matches!(i, Incoming::Event { .. }))
    else {
        unreachable!()
    };
    (t.join().unwrap(), reply, yaml.unwrap_or_default())
}

fn fields(yaml: &str) -> Vec<String> {
    yaml.split_whitespace().map(str::to_owned).collect()
}

fn same_data(got: &str, want: &str) {
    let tree = |y: &str| {
        let mut db = ydb::Ydb::new("t");
        db.write(y).unwrap();
        let mut lines = fields(&db.root().to_yaml());
        lines.sort();
        lines
    };
    assert_eq!(tree(got), tree(want), "got:\n{got}");
}

#[test]
fn the_hub_adds_the_default_values_if_the_datastore_asks_for_it() {
    let hub = Hub::start(defaults_options("add", Some("add")));
    assert_eq!(hub.peer("x").datastores()[0].message_defaults, "add");
    let (input, reply, event) = messages_with(&hub, Some("{delay: 5, step: [{n: 1}]}"));
    same_data(
        &input.unwrap(),
        "{delay: 5, force: 'false', load: 50, at: {unit: s}, tag: [a, b], \
         step: [{n: 1, ms: 10}], grace: 3}",
    );
    same_data(&reply.unwrap(), "{code: 0}");
    same_data(&event, "{ok: 'true'}");
}

#[test]
fn a_given_value_stays_and_a_false_when_or_another_case_gets_no_default() {
    let hub = Hub::start(defaults_options("given", Some("add")));
    let (input, ..) = messages_with(&hub, Some("{force: true, load: 9, tag: [z], power: true}"));
    same_data(
        &input.unwrap(),
        "{force: 'true', load: 9, tag: [z], power: 'true', wipe: 'true', at: {unit: s}, why: forced}",
    );
}

#[test]
fn without_the_setting_the_hub_keeps_each_message() {
    for (n, setting) in [None, Some("keep")].into_iter().enumerate() {
        let hub = Hub::start(defaults_options(&format!("keep{n}"), setting));
        let (input, reply, _) = messages_with(&hub, Some("{delay: 5}"));
        same_data(&input.unwrap(), "{delay: 5}");
        assert_eq!(reply.as_deref().map(str::trim).unwrap_or(""), "");
    }
}

#[test]
fn an_invalid_message_or_setting_is_refused() {
    let hub = Hub::start(defaults_options("bad", Some("add")));
    let mut owner = hub.peer("svc");
    owner
        .register(
            "main",
            "/svc",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            },
        )
        .unwrap();
    let e = hub
        .peer("ui")
        .call(
            "main",
            "/svc/reset",
            Some("{delay: x}"),
            Duration::from_secs(5),
        )
        .unwrap_err();
    assert_eq!(e.code(), "invalid", "{e}");
    let why = |o| match HubServer::new(o) {
        Ok(_) => panic!("the hub started"),
        Err(e) => e.to_string(),
    };
    let e = why(defaults_options("bad2", Some("all")));
    assert!(e.contains("`keep` or `add`"), "{e}");
    let mut o = defaults_options("bad3", Some("add"));
    o.datastores[0].schema = None;
    assert!(why(o).contains("needs a schema"));
}

#[test]
fn a_reply_is_checked_below_a_container_without_data() {
    let hub = Hub::start(defaults_options("reply", None));
    let mut owner = hub.peer("svc");
    owner
        .register(
            "main",
            "/svc",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            },
        )
        .unwrap();
    let t = std::thread::spawn(move || {
        let Incoming::Call(r) = wait_for(&mut owner, |i| matches!(i, Incoming::Call(_))) else {
            unreachable!()
        };
        owner.respond(&r, Some("{code: x}")).unwrap();
        owner
    });
    let e = hub
        .peer("ui")
        .call("main", "/svc/reset", None, Duration::from_secs(5))
        .unwrap_err();
    assert_eq!(e.code(), "invalid", "{e}");
    t.join().unwrap();
}

const CANDIDATE_MODULE: &str = r#"
module cand {
  yang-version 1.1;
  namespace "urn:cand";
  prefix c;
  container sys {
    leaf host { type string; }
    leaf domain { type string; }
    list port {
      key name;
      leaf name { type string; }
      leaf mtu { type uint16; }
      leaf speed { type uint16; mandatory true; }
    }
    list rule {
      key id;
      ordered-by user;
      leaf id { type string; }
    }
    leaf-list dns { type string; }
    leaf up { type leafref { path "../port/name"; } }
  }
}
"#;

fn candidate_datastores() -> Vec<DatastoreSpec> {
    let config = |name: &str, commit_to: Option<&str>| DatastoreSpec {
        schema: Some("cand".into()),
        content: Some("config".into()),
        commit_to: commit_to.map(str::to_owned),
        ..DatastoreSpec::new(name)
    };
    vec![
        config("running", None),
        config("candidate", Some("running")),
    ]
}

fn candidate_options(name: &str, datastores: Vec<DatastoreSpec>) -> HubOptions {
    let dir = std::env::temp_dir().join(format!("ydb-cand-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("cand.yang");
    std::fs::write(&file, CANDIDATE_MODULE).unwrap();
    HubOptions {
        schemas: vec![SchemaSpec {
            name: "cand".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores,
        ..HubOptions::default()
    }
}

fn content(p: &mut Peer, datastore: &str) -> String {
    p.get(datastore, "/sys").unwrap().yaml.unwrap_or_default()
}

const START: &str = "{host: a, domain: d, port: [{name: e0, speed: 1}, {name: e1, speed: 1}], \
                     rule: [{id: r1}, {id: r2}], dns: [x], up: e0}";

/// Put `START` in `running`.
fn started(p: &mut Peer) {
    p.merge("running", "/sys", START, false).unwrap();
}

#[test]
fn a_commit_gives_running_the_content_of_the_candidate() {
    let hub = Hub::start(candidate_options("commit", candidate_datastores()));
    let mut ui = hub.peer("ui");
    let mut program = hub.peer("portd");
    started(&mut ui);
    // a candidate without changes follows running
    same_data(
        &content(&mut ui, "candidate"),
        &content(&mut program, "running"),
    );
    let edits = [
        Edit::merge("/sys/port[name=e0]/mtu", "9000"),
        Edit::delete("/sys/port[name=e1]"),
        Edit::merge("/sys/port", "[{name: e2, speed: 2}]"),
        Edit::delete("/sys/domain"),
    ];
    ui.edit("candidate", &edits, false).unwrap();
    // a new order of a list of the user, and of a leaf-list
    ui.delete("candidate", "/sys/rule").unwrap();
    ui.merge("candidate", "/sys/rule", "[{id: r2}, {id: r1}]", false)
        .unwrap();
    ui.delete("candidate", "/sys/dns").unwrap();
    ui.merge("candidate", "/sys/dns", "[y, x]", false).unwrap();
    // nothing changes before the commit
    assert!(content(&mut program, "running").contains("e1"));
    program
        .register(
            "running",
            "/sys/**",
            Registration {
                initial: false,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    ui.commit("candidate").unwrap();
    same_data(
        &content(&mut ui, "running"),
        &content(&mut program, "candidate"),
    );
    let running = content(&mut ui, "running");
    assert!(running.contains("9000") && !running.contains("e1") && !running.contains("domain"));
    assert!(
        running.find("r2").unwrap() < running.find("r1").unwrap(),
        "{running}"
    );
    // only what is different is told: not the host, which did not change
    let mut paths = Vec::new();
    loop {
        let got = program.poll(Duration::from_millis(300)).unwrap();
        if got.is_empty() {
            break;
        }
        for i in got {
            if let Incoming::Change { path, .. } = i {
                paths.push(path);
            }
        }
    }
    assert!(
        !paths.is_empty() && !paths.iter().any(|p| p.contains("host")),
        "{paths:?}"
    );
}

#[test]
fn an_invalid_candidate_is_not_committed() {
    let hub = Hub::start(candidate_options("invalid", candidate_datastores()));
    let mut ui = hub.peer("ui");
    started(&mut ui);
    // incomplete content is fine in the candidate
    ui.merge("candidate", "/sys/port", "[{name: e9}]", false)
        .unwrap();
    for e in [
        ui.validate("candidate").unwrap_err(),
        ui.commit("candidate").unwrap_err(),
    ] {
        assert_eq!((e.layer(), e.code()), (Layer::Schema, "invalid"), "{e}");
        assert_eq!(e.error_tag(), "data-missing", "{e}");
    }
    assert!(!content(&mut ui, "running").contains("e9"));
    ui.validate("running").unwrap();
    ui.merge("candidate", "/sys/port[name=e9]/speed", "1", false)
        .unwrap();
    ui.validate("candidate").unwrap();
    ui.commit("candidate").unwrap();
    assert!(content(&mut ui, "running").contains("e9"));
}

#[test]
fn discard_gives_the_candidate_the_content_of_running_again() {
    let hub = Hub::start(candidate_options("discard", candidate_datastores()));
    let mut ui = hub.peer("ui");
    started(&mut ui);
    ui.merge("candidate", "/sys/host", "b", false).unwrap();
    // a change of running does not remove the changes of the candidate
    ui.merge("running", "/sys/domain", "e", false).unwrap();
    assert!(content(&mut ui, "candidate").contains("b"));
    ui.discard("candidate").unwrap();
    same_data(
        &content(&mut ui, "candidate"),
        &content(&mut hub.peer("x"), "running"),
    );
    // and after that it follows running
    ui.merge("running", "/sys/domain", "f", false).unwrap();
    assert!(content(&mut ui, "candidate").contains("f"));
}

#[test]
fn a_lock_keeps_others_out_and_its_end_discards_the_changes() {
    let hub = Hub::start(candidate_options("lock", candidate_datastores()));
    let mut ui = hub.peer("ui");
    let mut other = hub.peer("other");
    started(&mut ui);
    ui.merge("candidate", "/sys/host", "b", false).unwrap();
    // a candidate with changes cannot be locked
    assert_eq!(other.lock("candidate").unwrap_err().code(), "lock_denied");
    ui.discard("candidate").unwrap();
    for datastore in ["candidate", "running"] {
        other.lock(datastore).unwrap();
        let e = ui.commit("candidate").unwrap_err();
        assert_eq!(e.code(), "in_use", "{e}");
        other.unlock(datastore).unwrap();
    }
    ui.lock("candidate").unwrap();
    assert_eq!(other.discard("candidate").unwrap_err().code(), "in_use");
    ui.merge("candidate", "/sys/host", "c", false).unwrap();
    ui.unlock("candidate").unwrap();
    assert!(!content(&mut ui, "candidate").contains("host: c"));
    // the same when the connection ends
    let mut gone = hub.peer("gone");
    gone.lock("candidate").unwrap();
    gone.merge("candidate", "/sys/host", "z", false).unwrap();
    drop(gone);
    for _ in 0..50 {
        if !content(&mut ui, "candidate").contains("host: z") {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("the changes stayed");
}

#[test]
fn a_commit_is_saved_with_running() {
    let dir = std::env::temp_dir().join(format!("ydb-cand-saved-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let datastores = || {
        let mut d = candidate_datastores();
        d[0].persist = Some(dir.clone());
        d
    };
    {
        let hub = Hub::start(candidate_options("saved", datastores()));
        let mut ui = hub.peer("ui");
        started(&mut ui);
        ui.merge("candidate", "/sys/host", "saved", false).unwrap();
        ui.commit("candidate").unwrap();
    }
    let hub = Hub::start(candidate_options("saved", datastores()));
    let mut ui = hub.peer("ui");
    // the candidate gets the content of running at the start
    assert!(content(&mut ui, "candidate").contains("saved"));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn an_operation_in_the_wrong_datastore_is_refused() {
    let hub = Hub::start(candidate_options("wrong", candidate_datastores()));
    let mut ui = hub.peer("ui");
    assert_eq!(ui.commit("running").unwrap_err().code(), "bad_value");
    assert_eq!(ui.discard("running").unwrap_err().code(), "bad_value");
    assert_eq!(ui.commit("nowhere").unwrap_err().code(), "bad_value");
    assert_eq!(
        hub.peer("x").datastores()[1].commit_to.as_deref(),
        Some("running")
    );
    let plain = Hub::start(HubOptions::default());
    let e = plain.peer("ui").validate("main").unwrap_err();
    assert_eq!(e.code(), "bad_value", "{e}");
}

#[test]
fn settings_of_a_candidate_that_cannot_work_stop_the_hub() {
    let change = |f: fn(&mut Vec<DatastoreSpec>)| {
        let mut d = candidate_datastores();
        f(&mut d);
        match HubServer::new(candidate_options("bad", d)) {
            Ok(_) => panic!("the hub started"),
            Err(e) => e.to_string(),
        }
    };
    for (bad, why) in [
        (
            change(|d| d[1].commit_to = Some("nowhere".into())),
            "no datastore",
        ),
        (
            change(|d| d[1].commit_to = Some("candidate".into())),
            "itself",
        ),
        (
            change(|d| d[0].commit_to = Some("candidate".into())),
            "candidate itself",
        ),
        (change(|d| d[0].content = None), "content=config"),
        (
            change(|d| d[1].persist = Some("/tmp/never".into())),
            "no `persist`",
        ),
        (
            change(|d| {
                let mut second = d[1].clone();
                second.name = "other".into();
                d.push(second);
            }),
            "more than one candidate",
        ),
    ] {
        assert!(bad.contains(why), "{why}: {bad}");
    }
}

/// A hub with one `any` datastore `running` and the given `max_frame`.
fn frame_hub(max_frame: usize) -> Hub {
    Hub::start(HubOptions {
        datastores: vec![DatastoreSpec::new("running")],
        max_frame,
        ..HubOptions::default()
    })
}

/// A YAML mapping with `n` keys.
fn many_keys(n: usize) -> String {
    (0..n).map(|i| format!("k{i}: v\n")).collect()
}

#[test]
fn a_message_below_max_frame_passes_whatever_its_size_and_number_of_nodes() {
    let hub = frame_hub(16 * 1024 * 1024);
    let (mut a, mut b) = (hub.peer("a"), hub.peer("b"));
    // more than 1 MiB of text, then more than 100,000 nodes
    let long = "x".repeat(2 * 1024 * 1024);
    a.merge("running", "/long", &long, false).unwrap();
    a.merge("running", "/many", &many_keys(60_000), false)
        .unwrap();
    assert_eq!(
        b.get("running", "/long").unwrap().yaml.unwrap().trim(),
        long
    );
    let many = b.get("running", "/many").unwrap().yaml.unwrap();
    assert_eq!(many.lines().count(), 60_000);
    let sub = b
        .register("running", "/**", Registration::subscriber())
        .unwrap();
    wait_for(
        &mut b,
        |i| matches!(i, Incoming::Synced { reg: s } if *s == sub),
    );
}

#[test]
fn a_request_over_max_frame_fails_in_the_peer_and_the_connection_stays() {
    let hub = frame_hub(64 * 1024);
    let mut a = hub.peer("a");
    let e = a
        .merge("running", "/big", &"x".repeat(100 * 1024), false)
        .unwrap_err();
    assert!(e.to_string().contains("larger than"), "{e}");
    a.merge("running", "/small", "1", false).unwrap();
    assert_eq!(a.get("running", "/big").unwrap().yaml, None);
}

#[test]
fn an_answer_over_max_frame_is_refused() {
    let hub = frame_hub(64 * 1024);
    let mut a = hub.peer("a");
    for k in ["/a", "/b"] {
        a.merge("running", k, &"x".repeat(40 * 1024), false)
            .unwrap();
    }
    assert!(a.get("running", "/a").is_ok());
    assert_eq!(code(a.get("running", "/").unwrap_err()), "bad_value");
}

#[test]
fn a_snapshot_over_max_frame_comes_in_parts() {
    let hub = frame_hub(64 * 1024);
    let (mut a, mut b) = (hub.peer("a"), hub.peer("b"));
    for k in ["/a", "/b"] {
        a.merge("running", k, &"x".repeat(40 * 1024), false)
            .unwrap();
    }
    // the two values do not fit in one message, and each of them fits in one
    b.register("running", "/**", Registration::subscriber())
        .unwrap();
    let (mut changes, mut synced) = (0, false);
    for _ in 0..50 {
        if synced {
            break;
        }
        for i in b.poll(Duration::from_millis(100)).unwrap() {
            match i {
                Incoming::Change { yaml, .. } => {
                    assert!(yaml.unwrap().len() > 40 * 1024);
                    changes += 1;
                }
                Incoming::Synced { .. } => synced = true,
                other => panic!("{other:?}"),
            }
        }
    }
    assert!(synced, "no synced");
    assert_eq!(changes, 2);
}

const MIB: usize = 1024 * 1024;

impl Hub {
    fn peer_with_max_frame(&self, name: &str, max_frame: usize) -> Peer {
        let mut o = PeerOptions::new(name);
        o.max_frame = max_frame;
        Peer::connect(&self.addr, o).unwrap()
    }
}

#[test]
fn max_frame_is_16_mib_unless_set_and_at_most_32_mib() {
    assert_eq!(PeerOptions::new("a").max_frame, 16 * MIB);
    assert_eq!(HubOptions::default().max_frame, 16 * MIB);
    let hub = |max_frame| {
        HubServer::new(HubOptions {
            max_frame,
            ..HubOptions::default()
        })
    };
    assert!(hub(32 * MIB).is_ok());
    assert!(hub(32 * MIB + 1).is_err());
    let h = frame_hub(32 * MIB);
    h.peer_with_max_frame("a", 32 * MIB);
    for bad in [1023, 32 * MIB + 1] {
        let mut o = PeerOptions::new("a");
        o.max_frame = bad;
        assert!(Peer::connect(&h.addr, o).is_err(), "{bad}");
    }
}

#[test]
fn a_peer_and_a_hub_set_to_32_mib_move_more_than_16_mib() {
    let hub = frame_hub(32 * MIB);
    let mut a = hub.peer_with_max_frame("a", 32 * MIB);
    let long = "x".repeat(17 * MIB);
    a.merge("running", "/long", &long, false).unwrap();
    assert_eq!(
        a.get("running", "/long").unwrap().yaml.unwrap().trim(),
        long
    );
    // A peer with the default still takes no more than 16 MiB. It connects now: the work
    // above can take longer than the lease of a peer that sends nothing.
    let mut default = hub.peer("b");
    let refused = default.get("running", "/long").unwrap_err();
    assert_eq!(code(refused), "bad_value");
}

#[test]
fn a_notification_over_the_max_frame_of_a_peer_closes_only_that_peer() {
    let hub = frame_hub(4 * MIB);
    let mut a = hub.peer_with_max_frame("a", 4 * MIB);
    let mut small = hub.peer_with_max_frame("small", 64 * 1024);
    small
        .register(
            "running",
            "/**",
            Registration {
                initial: false,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    a.merge("running", "/big", &"x".repeat(100 * 1024), false)
        .unwrap();
    let closed = (0..50).any(|_| small.poll(Duration::from_millis(100)).is_err());
    assert!(closed, "the subscriber stayed connected");
    assert!(a.get("running", "/big").is_ok());
}

#[test]
fn a_call_or_an_answer_over_the_max_frame_of_the_receiver_is_refused() {
    let hub = Hub::start(HubOptions {
        max_frame: 4 * MIB,
        ..HubOptions::default()
    });
    let mut owner = hub.peer_with_max_frame("owner", 64 * 1024);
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
    let mut ui = hub.peer_with_max_frame("ui", 4 * MIB);
    let big = "x".repeat(100 * 1024);
    // the input does not fit the owner: the owner stays
    let e = ui
        .call("main", "/x", Some(&big), Duration::from_secs(5))
        .unwrap_err();
    assert_eq!(code(e), "bad_value");
    assert!(owner.get("main", "/x").is_ok());

    // the answer does not fit the requester: the requester stays
    let mut small = hub.peer_with_max_frame("small", 64 * 1024);
    let mut big_owner = hub.peer_with_max_frame("big", 4 * MIB);
    big_owner
        .register(
            "main",
            "/y",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            },
        )
        .unwrap();
    let answer = std::thread::spawn(move || {
        let call = match wait_for(&mut big_owner, |i| matches!(i, Incoming::Call(_))) {
            Incoming::Call(c) => c,
            _ => unreachable!(),
        };
        big_owner
            .respond(&call, Some(&"y".repeat(100 * 1024)))
            .unwrap();
    });
    let e = small
        .call("main", "/y", None, Duration::from_secs(5))
        .unwrap_err();
    assert_eq!(code(e), "bad_value");
    assert!(small.get("main", "/y").is_ok());
    answer.join().unwrap();
}

#[test]
fn a_key_value_can_hold_a_slash() {
    let hub = Hub::start(HubOptions::default());
    let (mut a, mut ui) = (hub.peer("a"), hub.peer("ui"));
    let entry = "/if/eth[name=ge-0/0/1]";
    let sub = ui
        .register(
            "main",
            entry,
            Registration {
                initial: false,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    a.register("main", entry, Registration::owner(0)).unwrap();
    a.merge("main", &format!("{entry}/mtu"), "1500", false)
        .unwrap();
    wait_for(&mut ui, |i| matches!(i, Incoming::Change { .. }));
    let got = ui.get("main", "/if/eth[name='ge-0/0/1']/mtu").unwrap();
    assert_eq!(got.yaml.unwrap().trim(), "1500");
    assert!(ui.get("main", "/if/eth[name=ge-0/0/1/mtu").is_err());
    assert!(sub > 0);
}

#[test]
fn every_spelling_of_a_node_meets_the_same_owner() {
    let hub = Hub::start(HubOptions::default());
    let (mut a, mut b) = (hub.peer("a"), hub.peer("b"));
    let calls = |priority: i64| Registration {
        handles: vec![Handle::Call],
        ..Registration::owner(priority)
    };
    let reg = own(&mut a, "main", "/if/eth[name=e0]", calls(5));
    a.merge("main", "/if/eth[name=e0]/m:mtu", "1500", false)
        .unwrap();
    for spelling in ["/if/eth/e0", "/if/eth[name='e0']", "/if/eth[name=\"e0\"]"] {
        // each spelling is the same path, and one path has `call` of one group
        let e = b.register("main", spelling, calls(0)).unwrap_err();
        assert_eq!(code(e), "denied", "{spelling}");
        // the owner gets the write of each spelling
        let at = format!("{spelling}/mtu");
        let refused = with_owner(&mut a, false, || b.merge("main", &at, "9", false));
        assert_eq!(refused.map_err(code), Err("denied".into()), "{spelling}");
    }
    // the owner writes with any of them
    a.merge("main", "/if/eth/e0/mtu", "1400", false).unwrap();
    let got = a.get("main", "/if/eth[name=e0]/mtu").unwrap();
    assert_eq!(got.yaml.unwrap().trim(), "1400");
    // and it gives up the path one time
    a.unregister(reg).unwrap();
    assert!(a.unregister(reg).is_err());
}

#[test]
fn a_subscriber_gets_a_write_of_another_spelling() {
    let hub = frame_hub(16 * MIB);
    let (mut a, mut ui) = (hub.peer("a"), hub.peer("ui"));
    a.merge("running", "/if/eth[name=e0]/m:mtu", "1", false)
        .unwrap();
    ui.register(
        "running",
        "/if/eth[name=e0]/mtu",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    for (i, path) in ["/if/eth/e0/mtu", "/if/eth[name='e0']/m:mtu"]
        .iter()
        .enumerate()
    {
        a.merge("running", path, &i.to_string(), false).unwrap();
        wait_for(&mut ui, |i| matches!(i, Incoming::Change { .. }));
    }
    // another entry is not of interest
    a.merge("running", "/if/eth/e1/mtu", "7", false).unwrap();
    let more = ui.poll(Duration::from_millis(300)).unwrap();
    assert!(more.is_empty(), "{more:?}");
}

const LIST_MODULE: &str = "module l { yang-version 1.1; namespace \"urn:l\"; prefix l;
  container ifs { list eth { key name; leaf name { type string; } leaf mtu { type uint16; } } }
  rpc reset; }";

fn list_hub() -> Hub {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-hub-list-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("l.yang");
    std::fs::write(&file, LIST_MODULE).unwrap();
    let hub = Hub::start(HubOptions {
        schemas: vec![SchemaSpec {
            name: "d".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores: vec![DatastoreSpec {
            schema: Some("d".into()),
            ..DatastoreSpec::new("main")
        }],
        ..HubOptions::default()
    });
    std::fs::remove_dir_all(&dir).unwrap();
    hub
}

#[test]
fn a_schema_gives_one_form_to_the_path_of_a_notification() {
    let hub = list_hub();
    let (mut a, mut ui) = (hub.peer("a"), hub.peer("ui"));
    ui.register(
        "main",
        "/l:ifs",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    a.register("main", "/ifs", Registration::owner(0)).unwrap();
    a.register("main", "/reset", Registration::owner(0))
        .unwrap();
    for spelling in ["/ifs/eth/ge-1/mtu", "/l:ifs/l:eth[name='ge-1']/mtu"] {
        a.merge("main", spelling, "1500", false).unwrap();
        match wait_for(&mut ui, |i| matches!(i, Incoming::Change { .. })) {
            Incoming::Change { path, .. } => assert_eq!(path, "/l:ifs/eth[name=ge-1]/mtu"),
            _ => unreachable!(),
        }
    }
    let got = ui.get("main", "/ifs/eth/ge-1/mtu").unwrap();
    assert_eq!(got.yaml.unwrap().trim(), "1500");
}

#[test]
fn a_path_that_the_schema_does_not_have_is_refused() {
    let hub = list_hub();
    let mut a = hub.peer("a");
    for path in [
        "/none",
        "/ifs/none",
        "/ifs/eth[mtu=1500]",
        "/ifs/eth[name=a][mtu=1]",
        "/ifs[name=a]",
    ] {
        assert_eq!(
            code(
                a.register("main", path, Registration::owner(0))
                    .unwrap_err()
            ),
            "bad_value",
            "{path}"
        );
        assert_eq!(
            code(a.get("main", path).unwrap_err()),
            "bad_value",
            "{path}"
        );
        assert_eq!(
            code(
                a.register(
                    "main",
                    path,
                    Registration {
                        initial: false,
                        ..Registration::subscriber()
                    }
                )
                .unwrap_err()
            ),
            "bad_value",
            "{path}"
        );
    }
    a.register(
        "main",
        "/ifs/eth/*/mtu",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    a.register(
        "main",
        "/**",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
}

#[test]
fn a_write_with_another_spelling_makes_stale_data_current() {
    let hub = Hub::start(HubOptions::default());
    let mut ui = hub.peer("ui");
    {
        let mut a = hub.peer("a");
        a.register("main", "/if/eth[name=e0]", Registration::owner(0))
            .unwrap();
        a.merge("main", "/if/eth[name=e0]/mtu", "1500", false)
            .unwrap();
    }
    let stale = || {
        let mut p = hub.peer("reader");
        p.get("main", "/if/eth[name='e0']/mtu").unwrap().stale
    };
    let end = std::time::Instant::now() + Duration::from_secs(5);
    while stale().is_empty() {
        assert!(std::time::Instant::now() < end, "never stale");
    }
    // another entry does not help
    ui.register("main", "/if", Registration::owner(0)).unwrap();
    ui.merge("main", "/if/eth/e1/mtu", "1", false).unwrap();
    assert!(!stale().is_empty());
    ui.merge("main", "/if/eth/e0/mtu", "1400", false).unwrap();
    assert!(stale().is_empty());
}

fn version(p: &mut Peer, datastore: &str) -> String {
    p.get(datastore, "/").unwrap().version
}

#[test]
fn the_version_of_a_datastore_changes_with_its_content() {
    let hub = Hub::start(HubOptions::default());
    let mut a = hub.peer("a");
    a.register("main", "/x", Registration::owner(0)).unwrap();
    let empty = version(&mut a, "main");
    assert!(!empty.is_empty());
    assert_eq!(version(&mut a, "main"), empty, "a read changes nothing");
    a.merge("main", "/x/y", "1", false).unwrap();
    let written = version(&mut a, "main");
    assert_ne!(written, empty);
    // a refused edit changes nothing
    assert_eq!(code(a.delete("main", "/x/z").unwrap_err()), "missing");
    a.remove("main", "/x/z").unwrap();
    assert_eq!(version(&mut a, "main"), written);
    a.delete("main", "/x/y").unwrap();
    let deleted = version(&mut a, "main");
    assert!(
        deleted != written && deleted != empty,
        "a version does not come back"
    );
}

#[test]
fn an_edit_with_an_old_version_is_refused() {
    let hub = Hub::start(HubOptions::default());
    let (mut a, mut b) = (hub.peer("a"), hub.peer("b"));
    a.register("main", "/x", Registration::owner(0)).unwrap();
    let read = version(&mut b, "main");
    a.edit_if("main", &read, &[Edit::merge("/x/y", "1")], false)
        .unwrap();
    let e = a
        .edit_if("main", &read, &[Edit::merge("/x/y", "2")], false)
        .unwrap_err();
    assert_eq!(e.error_tag(), "operation-failed", "{e:?}");
    assert_eq!(code(e), "version_mismatch");
    assert_eq!(a.get("main", "/x/y").unwrap().yaml.unwrap().trim(), "1");
    let now = version(&mut a, "main");
    a.edit_if("main", &now, &[Edit::merge("/x/y", "3")], false)
        .unwrap();
    assert_eq!(a.get("main", "/x/y").unwrap().yaml.unwrap().trim(), "3");
}

#[test]
fn a_version_of_another_hub_run_does_not_match() {
    let (one, two) = (
        Hub::start(HubOptions::default()),
        Hub::start(HubOptions::default()),
    );
    let (mut a, mut b) = (one.peer("a"), two.peer("b"));
    b.register("main", "/x", Registration::owner(0)).unwrap();
    let other = version(&mut a, "main");
    assert_ne!(other, version(&mut b, "main"));
    let e = b
        .edit_if("main", &other, &[Edit::merge("/x", "1")], false)
        .unwrap_err();
    assert_eq!(code(e), "version_mismatch");
}

#[test]
fn a_change_of_state_alone_keeps_the_version() {
    let datastores = vec![with_schema("main", DatastoreSpec::new("main"))];
    let hub = Hub::start(pair_options("version", datastores));
    let mut a = hub.peer("a");
    a.register("main", "/ports", Registration::owner(0))
        .unwrap();
    a.merge(
        "main",
        "/ports",
        "{port: [{name: e0, mtu: 1500, rx: 1}]}",
        false,
    )
    .unwrap();
    let before = version(&mut a, "main");
    a.merge("main", "/ports/port[name=e0]/rx", "2", false)
        .unwrap();
    assert_eq!(version(&mut a, "main"), before);
    a.merge("main", "/ports/port[name=e0]/mtu", "9000", false)
        .unwrap();
    let after = version(&mut a, "main");
    assert_ne!(after, before);
    // state that makes a list entry makes configuration
    a.merge("main", "/ports/port[name=e1]/rx", "1", false)
        .unwrap();
    assert_ne!(version(&mut a, "main"), after);
}

#[test]
fn the_removal_of_the_data_of_a_lost_owner_changes_the_version() {
    let hub = Hub::start(HubOptions::default());
    let (mut a, mut ui) = (hub.peer("a"), hub.peer("ui"));
    let remove = Registration {
        on_lost: OnLost::Remove,
        ..Registration::owner(0)
    };
    let reg = a.register("main", "/x", remove).unwrap();
    a.merge("main", "/x/y", "1", false).unwrap();
    let before = version(&mut ui, "main");
    a.unregister(reg).unwrap();
    assert_eq!(ui.get("main", "/x").unwrap().yaml, None);
    assert_ne!(version(&mut ui, "main"), before);
}

#[test]
fn a_commit_changes_the_version_of_its_target() {
    let hub = Hub::start(candidate_options("version", candidate_datastores()));
    let mut ui = hub.peer("ui");
    started(&mut ui);
    let running = version(&mut ui, "running");
    let candidate = version(&mut ui, "candidate");
    ui.merge("candidate", "/sys/host", "b", false).unwrap();
    assert_eq!(version(&mut ui, "running"), running);
    assert_ne!(version(&mut ui, "candidate"), candidate);
    ui.commit("candidate").unwrap();
    assert_ne!(version(&mut ui, "running"), running);
}

/// Is `fd` readable within `timeout`? This is what an event loop asks.
fn readable(fd: std::os::fd::RawFd, timeout: Duration) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let ms = i32::try_from(timeout.as_millis()).unwrap();
    let n = unsafe { libc::poll(&mut p, 1, ms) };
    assert!(n >= 0, "{}", std::io::Error::last_os_error());
    n == 1
}

#[test]
fn the_fd_is_readable_only_when_something_arrived() {
    let hub = Hub::start(HubOptions::default());
    let (mut ui, mut a) = (hub.peer("ui"), hub.peer("a"));
    a.register("main", "/x", Registration::owner(0)).unwrap();
    ui.register(
        "main",
        "/x/**",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    assert!(
        !readable(ui.fd(), Duration::from_millis(100)),
        "nothing yet"
    );
    a.merge("main", "/x/y", "1", false).unwrap();
    assert!(readable(ui.fd(), Duration::from_secs(2)), "a change");
    let got = ui.poll(Duration::ZERO).unwrap();
    assert!(matches!(got[..], [Incoming::Change { .. }]), "{got:?}");
    assert!(!readable(ui.fd(), Duration::from_millis(100)), "all taken");
}

#[test]
fn what_arrived_during_a_call_makes_the_fd_readable() {
    let hub = Hub::start(HubOptions::default());
    let mut a = hub.peer("a");
    own(&mut a, "main", "/x", Registration::owner(0));
    a.register(
        "main",
        "/x/**",
        Registration {
            initial: false,
            ..Registration::subscriber()
        },
    )
    .unwrap();
    // the change arrives before the reply of the edit, so the call reads it
    a.merge("main", "/x/y", "1", false).unwrap();
    assert!(readable(a.fd(), Duration::from_millis(100)));
    let got = a.poll(Duration::ZERO).unwrap();
    assert!(matches!(got[..], [Incoming::Change { .. }]), "{got:?}");
    assert!(!readable(a.fd(), Duration::from_millis(100)));
}

#[test]
fn a_peer_that_only_watches_its_fd_keeps_its_lease() {
    let hub = Hub::start(HubOptions::default());
    let mut o = PeerOptions::new("loop");
    o.lease_ms = Some(600);
    let mut p = Peer::connect(&hub.addr, o).unwrap();
    let removes = Registration {
        on_lost: OnLost::Remove,
        ..Registration::owner(0)
    };
    own(&mut p, "main", "/x", removes);
    p.merge("main", "/x", "1", false).unwrap();
    // an event loop: wait for the fd, then serve the peer without waiting
    let end = std::time::Instant::now() + Duration::from_secs(2);
    let mut wakes = 0;
    while std::time::Instant::now() < end {
        if readable(p.fd(), Duration::from_millis(100)) {
            wakes += 1;
            assert_eq!(p.poll(Duration::ZERO).unwrap(), []);
        }
    }
    assert!((5..50).contains(&wakes), "woke {wakes} times in 2 s");
    let mut ui = hub.peer("ui");
    assert_eq!(ui.get("main", "/x").unwrap().yaml.unwrap().trim(), "1");
}

#[test]
fn the_fd_stays_readable_after_the_hub_is_gone() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("a");
    let fd = p.fd();
    drop(hub);
    assert!(readable(fd, Duration::from_secs(2)));
    assert!(p.poll(Duration::ZERO).is_err());
    assert!(readable(fd, Duration::from_millis(100)));
    assert!(p.poll(Duration::ZERO).is_err());
}

/// The child of `a_write_to_a_gone_hub_does_not_end_a_c_program`: a peer in a program
/// that has the default action of `SIGPIPE`, as a C program has.
fn write_after_the_hub_is_gone(addr: &str) {
    // SAFETY: no handler runs; this only sets the default action.
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let mut p = Peer::connect(addr, PeerOptions::new("c")).unwrap();
    println!("ready");
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    let e = p.merge("main", "/x", "1", false).unwrap_err();
    println!("error: {e}");
}

#[test]
fn a_write_to_a_gone_hub_does_not_end_a_c_program() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};
    const VAR: &str = "YDB_SIGPIPE_HUB";
    if let Ok(addr) = std::env::var(VAR) {
        return write_after_the_hub_is_gone(&addr);
    }
    let hub = Hub::start(HubOptions::default());
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "a_write_to_a_gone_hub_does_not_end_a_c_program",
            "--nocapture",
        ])
        .env(VAR, &hub.addr)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|l| l.unwrap().ends_with("ready")));
    drop(hub);
    child.stdin.take().unwrap().write_all(b"go\n").unwrap();
    let rest: Vec<String> = lines.map(Result::unwrap).collect();
    let status = child.wait().unwrap();
    assert!(status.success(), "{status:?}: {rest:?}");
    assert!(rest.iter().any(|l| l.contains("error: ")), "{rest:?}");
}

// A write changes only the data of its owner (docs/write-ownership-design.md).
#[test]
fn a_provider_writes_above_the_data_of_another_provider() {
    // The data is state: with a schema, only state is of its owner.
    const MODULE: &str = "module own { yang-version 1.1; namespace urn:own; prefix o;
      container ifs { config false; list if { key name; leaf name { type string; }
        leaf mtu { type uint16; } leaf up { type boolean; } } } }";
    for with_schema in [false, true] {
        let dir =
            std::env::temp_dir().join(format!("ydb-own-{}-{with_schema}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("own.yang");
        std::fs::write(&file, MODULE).unwrap();
        let options = || HubOptions {
            schemas: vec![SchemaSpec {
                name: "own".into(),
                files: vec![file.clone()],
                search: vec![],
            }],
            datastores: vec![DatastoreSpec {
                schema: with_schema.then(|| "own".into()),
                persist: Some(dir.join("saved")),
                ..DatastoreSpec::new("main")
            }],
            ..HubOptions::default()
        };
        let mtu = |p: &mut Peer, name: &str| {
            let path = format!("/ifs/if[name={name}]/mtu");
            p.get("main", &path).unwrap().yaml
        };
        {
            let hub = Hub::start(options());
            let (mut p1, mut p2, mut ui) = (hub.peer("p1"), hub.peer("p2"), hub.peer("ui"));
            p1.register("main", "/ifs", Registration::owner(0)).unwrap();
            p2.register("main", "/ifs/if[name=e1]", Registration::owner(0))
                .unwrap();
            p1.merge("main", "/ifs/if[name=e0]/mtu", "1500", false)
                .unwrap();
            p2.merge("main", "/ifs/if[name=e1]/mtu", "9000", false)
                .unwrap();
            ui.register(
                "main",
                "/ifs/**",
                Registration {
                    local: true,
                    ..Registration::subscriber()
                },
            )
            .unwrap();
            // a replace above the entry of p2
            let all = [Edit::replace("/ifs", "if: [{name: e0, up: true}]")];
            p1.edit("main", &all, false).unwrap();
            assert_eq!(mtu(&mut p1, "e0"), None);
            assert_eq!(mtu(&mut p1, "e1").as_deref(), Some("9000\n"));
            // a change of the entry of p2 is refused, or dropped with `ignore`
            let other = "if: [{name: e0, mtu: 1400}, {name: e1, mtu: 1}]";
            let e = p1.merge("main", "/ifs", other, false).unwrap_err();
            assert_eq!(code(e), "not_owner", "{with_schema}");
            assert_eq!(mtu(&mut p1, "e0"), None);
            p1.merge("main", "/ifs", other, true).unwrap();
            assert_eq!(mtu(&mut p1, "e0").as_deref(), Some("1400\n"));
            assert_eq!(mtu(&mut p1, "e1").as_deref(), Some("9000\n"));
            // a subscriber that applies the messages has the content of the hub
            let hub_now = ui.get("main", "/ifs").unwrap().yaml;
            assert_eq!(
                ui.read("main", "/ifs").unwrap().yaml,
                hub_now,
                "{with_schema}"
            );
            // a delete removes only the data of p1
            p1.delete("main", "/ifs").unwrap();
            assert_eq!(mtu(&mut p1, "e0"), None);
            assert_eq!(mtu(&mut p1, "e1").as_deref(), Some("9000\n"));
            let hub_now = ui.get("main", "/ifs").unwrap().yaml;
            assert_eq!(
                ui.read("main", "/ifs").unwrap().yaml,
                hub_now,
                "{with_schema}"
            );
        }
        // the saved data has the same content
        let hub = Hub::start(options());
        let mut ui = hub.peer("ui");
        assert_eq!(mtu(&mut ui, "e0"), None, "{with_schema}");
        assert_eq!(
            mtu(&mut ui, "e1").as_deref(),
            Some("9000\n"),
            "{with_schema}"
        );
        drop(hub);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

// The hub takes the tag of a list in the payload of an edit (docs/ipc-design.md).
#[test]
fn an_edit_with_the_tag_of_a_list_makes_a_list_without_a_schema() {
    let dir = std::env::temp_dir().join(format!("ydb-list-tag-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let options = || HubOptions {
        datastores: vec![DatastoreSpec {
            persist: Some(dir.clone()),
            ..DatastoreSpec::new("main")
        }],
        ..HubOptions::default()
    };
    let mtu = |p: &mut Peer| p.get("main", "/ifs/if[name=e0]/mtu").unwrap().yaml;
    {
        let hub = Hub::start(options());
        let (mut p, mut ui) = (hub.peer("p"), hub.peer("ui"));
        p.register(
            "main",
            "/ifs",
            Registration {
                handles: vec![Handle::Call],
                ..Registration::owner(0)
            },
        )
        .unwrap();
        let sub = ui
            .register(
                "main",
                "/ifs/**",
                Registration {
                    initial: false,
                    ..Registration::subscriber()
                },
            )
            .unwrap();
        let entries = |p: &mut Peer| {
            let all = p.get("main", "/ifs").unwrap().yaml.unwrap();
            all.matches("name: e0").count()
        };
        // without the tag, the sequence is no list: a merge adds an entry
        let plain = [Edit::replace("/ifs", "if: [{name: e0, mtu: 1}]")];
        p.edit("main", &plain, false).unwrap();
        p.merge("main", "/ifs", "if: [{name: e0, mtu: 5}]", false)
            .unwrap();
        assert_eq!(entries(&mut p), 2);
        // with the tag, the entries merge by their key
        let tagged = "{if: !ydb!list:name [{name: e0, mtu: 1}], tag: !ydb!leaf-list [a, b]}";
        p.edit("main", &[Edit::replace("/ifs", tagged)], false)
            .unwrap();
        p.merge("main", "/ifs", "if: [{name: e0, mtu: 5}]", false)
            .unwrap();
        assert_eq!(entries(&mut p), 1);
        assert_eq!(mtu(&mut p).as_deref(), Some("5\n"));
        p.merge("main", "/ifs/if[name=e0]/mtu", "2", false).unwrap();
        // a program gets YAML without tags
        let all = p.get("main", "/ifs").unwrap().yaml.unwrap();
        assert!(!all.contains('!'), "{all}");
        let mut seen = 0;
        let end = Instant::now() + Duration::from_secs(5);
        while seen < 6 && Instant::now() < end {
            for i in ui.poll(Duration::from_millis(50)).unwrap() {
                if let Incoming::Change { reg: s, yaml, .. } = i {
                    assert_eq!(s, sub);
                    assert!(!yaml.unwrap_or_default().contains('!'));
                    seen += 1;
                }
            }
        }
        assert_eq!(seen, 6, "the second replace gives a delete and a write");
        // only the tags of a list, and only in an edit
        let typed = [Edit::merge("/ifs", "n: !ydb!uint16 5")];
        assert!(p.edit("main", &typed, false).is_err());
        assert!(p.event("main", "/ifs", "tag: !ydb!leaf-list [a]").is_err());
        let call = p.call(
            "main",
            "/ifs",
            Some("tag: !ydb!leaf-list [a]"),
            Duration::from_secs(1),
        );
        assert!(matches!(call, Err(Error::Yaml(_))), "{call:?}");
    }
    // the saved data keeps the list
    let hub = Hub::start(options());
    let mut ui = hub.peer("ui");
    assert_eq!(mtu(&mut ui).as_deref(), Some("2\n"));
    drop(hub);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A hub that saves on another thread (docs/hub-threads-design.md).
fn saved_hub(dir: &std::path::Path, persist_thread: PersistThread) -> Hub {
    Hub::start(HubOptions {
        datastores: vec![DatastoreSpec {
            persist: Some(dir.to_owned()),
            ..DatastoreSpec::new("main")
        }],
        persist_thread,
        ..HubOptions::default()
    })
}

#[test]
fn a_hub_with_a_persist_thread_has_each_edit_that_it_answered_on_the_disk() {
    let dir = std::env::temp_dir().join(format!("ydb-persist-thread-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let hub = saved_hub(&dir, PersistThread::Wait);
        let mut ui = hub.peer("ui");
        ui.register(
            "main",
            "/**",
            Registration {
                initial: false,
                ..Registration::subscriber()
            },
        )
        .unwrap();
        let writers: Vec<_> = (0..4)
            .map(|w| {
                let mut p = hub.peer(&format!("w{w}"));
                let log = dir.join("log");
                std::thread::spawn(move || {
                    p.register("main", &format!("/w{w}"), Registration::owner(0))
                        .unwrap();
                    for i in 0..25 {
                        let path = format!("/w{w}/k{i}");
                        p.merge("main", &path, "1", false).unwrap();
                        // the hub said "ok", so the record is in the file
                        let text = std::fs::read_to_string(&log).unwrap();
                        assert!(text.contains(&path), "{path} is not in the log");
                    }
                })
            })
            .collect();
        for w in writers {
            w.join().unwrap();
        }
        let mut seen = 0;
        let end = Instant::now() + Duration::from_secs(10);
        while seen < 100 && Instant::now() < end {
            for i in ui.poll(Duration::from_millis(50)).unwrap() {
                seen += usize::from(matches!(i, Incoming::Change { .. }));
            }
        }
        assert_eq!(seen, 100);
    }
    // a hub that saves at once reads the same files
    let hub = saved_hub(&dir, PersistThread::Off);
    let mut p = hub.peer("p");
    for w in 0..4 {
        let all = p.get("main", &format!("/w{w}")).unwrap().yaml.unwrap();
        assert_eq!(all.lines().count(), 25, "{all}");
    }
    drop(hub);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_hub_with_a_persist_thread_and_no_saved_datastore_works_as_before() {
    let hub = Hub::start(HubOptions {
        persist_thread: PersistThread::Wait,
        ..HubOptions::default()
    });
    let mut p = hub.peer("p");
    p.register("main", "/a", Registration::owner(0)).unwrap();
    p.merge("main", "/a/x", "1", false).unwrap();
    assert_eq!(p.get("main", "/a/x").unwrap().yaml.as_deref(), Some("1\n"));
    // and an edit that the hub refuses gets its error
    assert_eq!(code(p.delete("main", "/a/none").unwrap_err()), "missing");
}

#[test]
fn a_hub_that_does_not_wait_for_the_disk_saves_its_edits_too() {
    let dir = std::env::temp_dir().join(format!("ydb-persist-nowait-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    {
        let hub = saved_hub(&dir, PersistThread::NoWait);
        let mut p = hub.peer("p");
        p.register("main", "/a", Registration::owner(0)).unwrap();
        for i in 0..50 {
            p.merge("main", &format!("/a/k{i}"), "1", false).unwrap();
        }
        // the hub puts the records that wait on the disk before it ends
    }
    let hub = saved_hub(&dir, PersistThread::Off);
    let all = hub.peer("p").get("main", "/a").unwrap().yaml.unwrap();
    assert_eq!(all.lines().count(), 50, "{all}");
    drop(hub);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_hub_with_threads_for_the_sockets_serves_its_peers() {
    let hub = Hub::start(HubOptions {
        io_threads: 3,
        ..HubOptions::default()
    });
    let mut ui = hub.peer("ui");
    let sub = ui
        .register(
            "main",
            "/**",
            Registration {
                initial: false,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    let writers: Vec<_> = (0..6)
        .map(|w| {
            let mut p = hub.peer(&format!("w{w}"));
            std::thread::spawn(move || {
                p.register("main", &format!("/w{w}"), Registration::owner(0))
                    .unwrap();
                for i in 0..50 {
                    p.merge("main", &format!("/w{w}/k"), &i.to_string(), false)
                        .unwrap();
                }
                // an edit that the hub refuses gets its error
                let e = p.delete("main", &format!("/w{w}/none")).unwrap_err();
                assert_eq!(code(e), "missing");
                assert_eq!(
                    p.get("main", &format!("/w{w}/k")).unwrap().yaml.as_deref(),
                    Some("49\n")
                );
            })
        })
        .collect();
    for w in writers {
        w.join().unwrap();
    }
    // each change comes, and the changes of one writer keep their order
    let mut last: std::collections::HashMap<String, i64> = Default::default();
    let mut seen = 0;
    let end = Instant::now() + Duration::from_secs(10);
    while seen < 300 && Instant::now() < end {
        for i in ui.poll(Duration::from_millis(50)).unwrap() {
            if let Incoming::Change {
                reg: s, path, yaml, ..
            } = i
            {
                assert_eq!(s, sub);
                let n: i64 = yaml.unwrap().trim().parse().unwrap();
                let before = last.insert(path.clone(), n).unwrap_or(-1);
                assert_eq!(n, before + 1, "{path}");
                seen += 1;
            }
        }
    }
    assert_eq!(seen, 300);
}

#[test]
fn a_hub_with_threads_for_the_sockets_closes_a_peer_that_sends_too_much() {
    let hub = Hub::start(HubOptions {
        io_threads: 2,
        max_frame: 4096,
        ..HubOptions::default()
    });
    let mut p = hub.peer("p");
    p.register("main", "/a", Registration::owner(0)).unwrap();
    p.merge("main", "/a/x", "1", false).unwrap();
    let large = "v".repeat(8192);
    assert!(p.merge("main", "/a/y", &large, false).is_err());
    // the hub still works
    let mut q = hub.peer("q");
    assert_eq!(q.get("main", "/a/x").unwrap().yaml.as_deref(), Some("1\n"));
}

#[test]
fn a_hub_refuses_too_many_threads_for_the_sockets() {
    let e = HubServer::new(HubOptions {
        io_threads: 65,
        ..HubOptions::default()
    });
    assert!(e.is_err_and(|e| e.to_string().contains("io_threads")));
}

#[test]
fn an_owner_without_a_handler_answers_no_handler() {
    let hub = Hub::start(HubOptions::default());
    let mut fan = hub.peer("fan");
    let mut ui = hub.peer("ui");
    fan.register(
        "main",
        "/fan",
        Registration {
            handles: vec![Handle::Call],
            ..Registration::owner(0)
        },
    )
    .unwrap();
    let t = std::thread::spawn(move || {
        let Incoming::Call(r) = wait_for(&mut fan, |i| matches!(i, Incoming::Call(_))) else {
            unreachable!()
        };
        let e = fan.respond_error(&r, "no_handlr", "typo").unwrap_err();
        assert!(matches!(e, Error::InvalidValue(_)), "{e:?}");
        fan.respond_error(&r, "no_handler", "the peer has no callback for this call")
            .unwrap();
        fan
    });
    let e = ui
        .call("main", "/fan/reset", None, Duration::from_secs(5))
        .unwrap_err();
    assert_eq!(e.error_tag(), "operation-not-supported");
    assert_eq!(e.layer(), ydb::Layer::Protocol);
    assert_eq!(code(e), "no_handler");
    t.join().unwrap();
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
  deviation /x:top/x:x { deviate not-supported; }
}
";

/// A directory with the modules of the library tests.
fn library_dir(test: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ydb-hub-library-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in [
        ("a.yang", LIB_A),
        ("a-sub.yang", LIB_A_SUB),
        ("b.yang", LIB_B),
        ("dev.yang", LIB_DEV),
    ] {
        std::fs::write(dir.join(file), text).unwrap();
    }
    dir
}

/// A hub with the schema `device` (`a` and `dev`), the datastore `running` with it and the
/// datastore `scratch` without a schema.
fn library_hub(dir: &std::path::Path) -> Hub {
    Hub::start(HubOptions {
        schemas: vec![SchemaSpec {
            name: "device".into(),
            files: vec![dir.join("a.yang"), dir.join("dev.yang")],
            search: vec![dir.to_path_buf()],
        }],
        datastores: vec![
            DatastoreSpec {
                schema: Some("device".into()),
                ..DatastoreSpec::new("running")
            },
            DatastoreSpec::new("scratch"),
        ],
        ..HubOptions::default()
    })
}

fn library_module(name: &str, revision: Option<&str>, namespace: &str) -> LibraryModule {
    LibraryModule {
        name: name.into(),
        revision: revision.map(str::to_owned),
        namespace: namespace.into(),
        submodules: Vec::new(),
        features: Vec::new(),
        deviations: Vec::new(),
    }
}

#[test]
fn a_peer_gets_the_library_of_the_hub() {
    let dir = library_dir("library");
    let hub = library_hub(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
    let mut p = hub.peer("p");
    let library = p.get_library().unwrap();
    assert_eq!(library.content_id.len(), 16);
    let want = Library {
        content_id: library.content_id.clone(),
        schemas: vec![LibrarySchema {
            name: "device".into(),
            modules: vec![
                LibraryModule {
                    submodules: vec![("a-sub".into(), Some("2024-01-01".into()))],
                    features: vec!["f".into()],
                    deviations: vec!["dev".into()],
                    ..library_module("a", Some("2024-02-01"), "urn:a")
                },
                library_module("dev", None, "urn:dev"),
            ],
            import_only: vec![library_module("b", Some("2020-01-01"), "urn:b")],
        }],
        datastores: vec![
            LibraryDatastore {
                name: "running".into(),
                schema: Some("device".into()),
            },
            LibraryDatastore {
                name: "scratch".into(),
                schema: None,
            },
        ],
    };
    assert_eq!(library, want);
}

#[test]
fn a_peer_gets_the_text_of_a_module() {
    let dir = library_dir("module");
    let hub = library_hub(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
    let mut p = hub.peer("p");
    assert_eq!(
        p.get_module("a", None).unwrap(),
        ModuleText {
            name: "a".into(),
            revision: Some("2024-02-01".into()),
            text: LIB_A.into(),
        }
    );
    let sub = p.get_module("a-sub", Some("2024-01-01")).unwrap();
    assert_eq!(sub.text, LIB_A_SUB);
    assert_eq!(code(p.get_module("none", None).unwrap_err()), "bad_value");
    assert_eq!(
        code(p.get_module("a", Some("1999-01-01")).unwrap_err()),
        "bad_value"
    );
}

#[test]
fn a_peer_compiles_the_schema_of_the_hub_from_the_texts() {
    let dir = library_dir("compile");
    let hub = library_hub(&dir);
    let other = library_hub(&dir);
    let mut files = SchemaSet::new();
    files.load_file(dir.join("a.yang")).unwrap();
    files.load_file(dir.join("dev.yang")).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let mut p = hub.peer("p");
    let library = p.get_library().unwrap();
    assert_eq!(
        library.content_id,
        other.peer("q").get_library().unwrap().content_id
    );
    let mut given = SchemaSet::new();
    let schema = &library.schemas[0];
    for m in schema.modules.iter().chain(&schema.import_only) {
        let t = p.get_module(&m.name, m.revision.as_deref()).unwrap();
        given.add_text(&t.text).unwrap();
        for (sub, revision) in &m.submodules {
            let t = p.get_module(sub, revision.as_deref()).unwrap();
            given.add_text(&t.text).unwrap();
        }
    }
    for m in &schema.modules {
        given.load_module(&m.name).unwrap();
    }
    let data = Node::from_yaml("top: {y: 2}").unwrap();
    let root = Path::parse("/").unwrap();
    assert_eq!(
        given.to_xml(&data, &root).unwrap(),
        files.to_xml(&data, &root).unwrap()
    );
}

// The data of a `load` can have the tag of a list (docs/owner-load-design.md).
#[test]
fn a_load_with_the_tag_of_a_list_makes_a_list_without_a_schema() {
    let hub = Hub::start(HubOptions::default());
    let (mut a, mut b) = (hub.peer("a"), hub.peer("b"));
    let data = "ifs: {if: !ydb!list:name [{name: e0, mtu: 1}]}";
    support::own_with(&mut a, "main", "/ifs", Registration::owner(0), Some(data));
    // the entries merge by their key: the sequence is a list
    a.merge(
        "main",
        "/ifs",
        "if: !ydb!list:name [{name: e0, mtu: 2}]",
        false,
    )
    .unwrap();
    let now = b.get("main", "/ifs").unwrap().yaml.unwrap();
    assert_eq!(now, "if:\n  - mtu: 2\n    name: e0\n");
    // the answer to a call takes no tag
    let calls = Registration {
        handles: vec![Handle::Call],
        ..Registration::owner(0)
    };
    own(&mut a, "main", "/svc", calls);
    let wait = Duration::from_millis(500);
    let answered = std::thread::scope(|s| {
        let t = s.spawn(|| b.call("main", "/svc", None, wait));
        loop {
            for i in a.poll(Duration::from_millis(10)).unwrap() {
                if let Incoming::Call(c) = i {
                    a.respond(&c, Some("tag: !ydb!leaf-list [x]")).unwrap();
                    return t.join().unwrap();
                }
            }
        }
    });
    assert!(answered.is_err(), "{answered:?}");
}
