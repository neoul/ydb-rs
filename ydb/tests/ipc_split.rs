//! Content that is larger than one message comes in parts (docs/ipc-design.md).
//!
//! Each test has two subscribers on one hub. `whole` has the standard `max_frame` and gets the
//! content in one message. `parts` has the smallest `max_frame` and gets it in parts. Their
//! local data must be the same.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreSpec, HubOptions, HubServer, Incoming, Peer, PeerOptions, Registration, SchemaSpec,
};

static N: AtomicUsize = AtomicUsize::new(0);

/// The smallest `max_frame` that a peer can set.
const SMALL: usize = 1024;

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start(options: HubOptions) -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-split-test-{}-{n}", std::process::id());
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

    /// A peer that reads no message larger than `SMALL`.
    fn small(&self, name: &str) -> Peer {
        let options = PeerOptions {
            max_frame: SMALL,
            ..PeerOptions::new(name)
        };
        Peer::connect(&self.addr, options).unwrap()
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

/// A hub whose datastore `running` has the schema `module`.
fn with_module(module: &str) -> Hub {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-split-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("dev.yang");
    std::fs::write(&file, module).unwrap();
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
    hub
}

/// The number of `change` events that `peer` has until `synced` comes. Each of them but the
/// last tells that more parts come.
fn changes_until_synced(peer: &mut Peer) -> usize {
    let mut flags = Vec::new();
    let end = Instant::now() + Duration::from_secs(10);
    while Instant::now() < end {
        for i in peer.poll(Duration::from_millis(50)).unwrap() {
            match i {
                Incoming::Change { more, .. } => flags.push(more),
                Incoming::Synced { .. } => {
                    let last = flags.len().saturating_sub(1);
                    for (i, more) in flags.iter().enumerate() {
                        assert_eq!(*more, i < last, "part {i} of {}", flags.len());
                    }
                    return flags.len();
                }
                other => panic!("{other:?}"),
            }
        }
    }
    panic!("no synced, {} changes", flags.len());
}

/// The local data of `peer` at `path`, after the hub answered a request. So the peer has
/// read each message that the hub sent before.
fn local(peer: &mut Peer, datastore: &str, path: &str) -> Option<String> {
    // an error is an answer too
    let _ = peer.get(datastore, "/none");
    peer.read(datastore, path).unwrap().yaml
}

/// The two peers have the same local data at each path, and `whole` has that of the hub.
#[track_caller]
fn same(whole: &mut Peer, parts: &mut Peer, datastore: &str, paths: &[&str]) {
    for path in paths {
        let hub = whole.get(datastore, path).unwrap().yaml;
        let one = local(whole, datastore, path);
        let many = local(parts, datastore, path);
        assert!(one.is_some(), "{path} has no data");
        assert_eq!(one, hub, "{path}: one message");
        assert_eq!(many, one, "{path}: parts");
    }
}

/// Text of `len` characters that starts with `start`.
fn text(start: &str, len: usize) -> String {
    format!("{start}-{}", "x".repeat(len))
}

/// Data without a schema: lists that paths make, a list in a list, sequences without keys,
/// an empty mapping and a deep branch.
fn write_plain(p: &mut Peer) {
    p.register("main", "/", Registration::owner(0)).unwrap();
    for i in 0..30 {
        let at = format!("/a/if[name=e{i}]");
        p.merge("main", &format!("{at}/mtu"), "1500", false)
            .unwrap();
        p.merge("main", &format!("{at}/descr"), &text("port", 40), false)
            .unwrap();
        p.merge(
            "main",
            &format!("{at}/addr[ip=10.0.{i}.1]/len"),
            "24",
            false,
        )
        .unwrap();
    }
    // one entry that is larger than a message
    for i in 0..60 {
        let at = format!("/a/if[name=big]/addr[ip=10.9.{i}.1]");
        p.merge("main", &format!("{at}/note"), &text("n", 30), false)
            .unwrap();
    }
    // a sequence without keys keeps its order and the values that come two times
    let words: Vec<String> = (0..120).map(|i| format!("w{}", i % 7)).collect();
    p.merge(
        "main",
        "/a/words",
        &format!("[{}]", words.join(", ")),
        false,
    )
    .unwrap();
    let rows: Vec<String> = (0..40)
        .map(|i| format!("{{t: {}, text: {}}}", i % 5, text("row", 30)))
        .collect();
    p.merge("main", "/a/log", &format!("[{}]", rows.join(", ")), false)
        .unwrap();
    p.merge("main", "/a/empty", "{}", false).unwrap();
    p.merge("main", "/a/d1/d2/d3/d4/d5/d6/d7/d8/leaf", "deep", false)
        .unwrap();
    p.merge("main", "/b", "{x: 1, y: [1, 1, 2]}", false)
        .unwrap();
}

const PLAIN_PATHS: [&str; 10] = [
    "/",
    "/a",
    "/a/if",
    "/a/if[name=e7]",
    "/a/if[name=big]",
    "/a/if[name=big]/addr",
    "/a/words",
    "/a/log",
    "/a/empty",
    "/a/d1/d2/d3/d4/d5/d6/d7/d8",
];

#[test]
fn the_content_of_now_in_parts_is_the_content_in_one_message_without_a_schema() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    write_plain(&mut p);
    let (mut whole, mut parts) = (hub.peer("whole"), hub.small("parts"));
    whole
        .register(
            "main",
            "/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    parts
        .register(
            "main",
            "/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    assert_eq!(changes_until_synced(&mut whole), 1);
    assert!(changes_until_synced(&mut parts) > 10);
    same(&mut whole, &mut parts, "main", &PLAIN_PATHS);
}

const MODULE: &str = "module dev { yang-version 1.1; namespace urn:dev; prefix d;
  container ifs {
    list if { key name; leaf name { type string; } leaf mtu { type uint16; }
      leaf descr { type string; }
      list addr { key ip; leaf ip { type string; } leaf len { type uint8; }
        leaf note { type string; } }
      leaf-list tag { type string; }
      leaf-list order { type string; ordered-by user; } }
    list route { key \"dst via\"; leaf dst { type string; } leaf via { type string; }
      leaf metric { type uint8; } }
    list rule { key id; ordered-by user; leaf id { type string; } leaf act { type string; } }
    container on { presence \"it is on\"; } }
  container sys { leaf name { type string; } } }";

/// Data with a schema: lists, a list with two keys, lists and leaf-lists in the order of
/// the user, a presence container and an entry that is larger than a message.
fn write_schema(w: &mut Peer) {
    for i in 0..30 {
        let at = format!("/ifs/if[name=e{i}]");
        let yaml = format!(
            "{{mtu: 1500, descr: {}, addr: [{{ip: 10.0.{i}.1, len: 24}}], tag: [b, a]}}",
            text("port", 40)
        );
        w.merge("running", &at, &yaml, false).unwrap();
    }
    for i in 0..60 {
        let at = format!("/ifs/if[name=big]/addr[ip=10.9.{i}.1]/note");
        w.merge("running", &at, &text("n", 30), false).unwrap();
    }
    // the order of the user is not the order of the names
    let order: Vec<String> = (0..150).map(|i| format!("v{}", (i * 37) % 150)).collect();
    let at = "/ifs/if[name=big]/order";
    w.merge("running", at, &format!("[{}]", order.join(", ")), false)
        .unwrap();
    for i in 0..60 {
        let at = format!("/ifs/rule[id=r{}]/act", (i * 37) % 60);
        w.merge("running", &at, &text("act", 20), false).unwrap();
        let at = format!("/ifs/route[dst=10.{i}.0.0/16][via=192.168.0.{i}]/metric");
        w.merge("running", &at, "5", false).unwrap();
    }
    w.merge("running", "/ifs/on", "{}", false).unwrap();
    w.merge("running", "/sys/name", "r1", false).unwrap();
}

const SCHEMA_PATHS: [&str; 10] = [
    "/",
    "/ifs",
    "/ifs/if",
    "/ifs/if[name=e7]",
    "/ifs/if[name=e7]/tag",
    "/ifs/if[name=big]",
    "/ifs/if[name=big]/order",
    "/ifs/route",
    "/ifs/rule",
    "/ifs/on",
];

#[test]
fn the_content_of_now_in_parts_is_the_content_in_one_message_with_a_schema() {
    let hub = with_module(MODULE);
    let mut w = hub.peer("w");
    write_schema(&mut w);
    let (mut whole, mut parts) = (hub.peer("whole"), hub.small("parts"));
    whole
        .register(
            "running",
            "/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    parts
        .register(
            "running",
            "/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    assert_eq!(changes_until_synced(&mut whole), 1);
    assert!(changes_until_synced(&mut parts) > 10);
    same(&mut whole, &mut parts, "running", &SCHEMA_PATHS);
}

#[test]
fn a_change_that_is_larger_than_a_message_comes_in_parts() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    p.register("main", "/", Registration::owner(0)).unwrap();
    p.merge("main", "/a/if[name=e0]/mtu", "1500", false)
        .unwrap();
    let (mut whole, mut parts) = (hub.peer("whole"), hub.small("parts"));
    whole
        .register(
            "main",
            "/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    parts
        .register(
            "main",
            "/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    assert_eq!(changes_until_synced(&mut whole), 1);
    assert_eq!(changes_until_synced(&mut parts), 1);
    let entries: Vec<String> = (0..40)
        .map(|i| format!("{{name: n{i}, descr: {}}}", text("port", 40)))
        .collect();
    let words: Vec<String> = (0..120).map(|i| format!("w{}", i % 7)).collect();
    let yaml = format!(
        "{{if: [{}], words: [{}]}}",
        entries.join(", "),
        words.join(", ")
    );
    p.merge("main", "/a", &yaml, false).unwrap();
    // each part but the last tells that more parts of the change come
    let flags = |peer: &mut Peer| -> Vec<bool> {
        let _ = peer.get("main", "/none");
        let events = peer.poll(Duration::ZERO).unwrap().into_iter();
        events
            .map(|i| match i {
                Incoming::Change { more, .. } => more,
                other => panic!("{other:?}"),
            })
            .collect()
    };
    assert_eq!(flags(&mut whole), [false]);
    let of_parts = flags(&mut parts);
    assert!(of_parts.len() > 3, "{of_parts:?}");
    let last = of_parts.len() - 1;
    for (i, more) in of_parts.iter().enumerate() {
        assert_eq!(*more, i < last, "part {i}");
    }
    same(
        &mut whole,
        &mut parts,
        "main",
        &["/", "/a/if", "/a/if[name=n39]", "/a/words"],
    );
    // a small change after it comes as it is
    p.merge("main", "/a/if[name=e0]/mtu", "9000", false)
        .unwrap();
    assert_eq!(flags(&mut parts), [false]);
    same(&mut whole, &mut parts, "main", &["/a/if[name=e0]"]);
}

#[test]
fn a_value_that_is_larger_than_a_message_after_other_parts_sends_no_part() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    p.register("main", "/", Registration::owner(0)).unwrap();
    // members that fill some parts, then one that no part can hold
    for i in 0..4 {
        p.merge("main", &format!("/a/m{i}"), &text("v", SMALL / 2), false)
            .unwrap();
    }
    p.merge("main", "/a/z", &text("v", 2 * SMALL), false)
        .unwrap();
    let mut parts = hub.small("parts");
    let _ = parts.register("main", "/**", Registration::subscriber());
    let mut changes = 0;
    let end = Instant::now() + Duration::from_secs(10);
    // the events that came before the end of the connection, then the error
    while Instant::now() < end {
        match parts.poll(Duration::from_millis(50)) {
            Ok(events) => {
                changes += events
                    .iter()
                    .filter(|i| matches!(i, Incoming::Change { .. }))
                    .count()
            }
            Err(_) => break,
        }
    }
    assert!(!parts.connected());
    // the peer got no part of the content, as it gets nothing of a value that is too large
    assert_eq!(changes, 0);
}

#[test]
fn a_value_that_is_larger_than_a_message_ends_the_connection() {
    let hub = Hub::start(HubOptions::default());
    let mut p = hub.peer("p");
    p.register("main", "/", Registration::owner(0)).unwrap();
    p.merge("main", "/a/small", "1", false).unwrap();
    p.merge("main", "/a/large", &text("v", 2 * SMALL), false)
        .unwrap();
    let mut parts = hub.small("parts");
    // no part of the content can hold the value
    let _ = parts.register(
        "main",
        "/**",
        Registration {
            local: true,
            ..Registration::subscriber()
        },
    );
    assert!(parts.get("main", "/a/small").is_err());
    assert!(!parts.connected());
    // a peer that reads a larger message gets it
    let mut whole = hub.peer("whole");
    whole
        .register(
            "main",
            "/**",
            Registration {
                local: true,
                ..Registration::subscriber()
            },
        )
        .unwrap();
    let got = local(&mut whole, "main", "/a/large").unwrap();
    assert_eq!(got.trim().len(), 2 * SMALL + 2);
}
