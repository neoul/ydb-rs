//! A peer that saves the configuration (docs/storage-peer-design.md).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreSpec, HubOptions, HubServer, Incoming, Nodes, OnLost, OwnerSpec, Peer, PeerOptions,
    Registration, SchemaSpec, Storage,
};

static N: AtomicUsize = AtomicUsize::new(0);

const MODULE: &str = "module d {
  yang-version 1.1;
  namespace urn:d; prefix d;
  container if {
    list port {
      key name;
      leaf name { type string; }
      leaf mtu { type uint16; }
      leaf rx { config false; type uint32; }
    }
  }
  container vlan { list id { key vid; leaf vid { type uint16; } leaf text { type string; } } }
  container acl { list rule { key id; ordered-by user;
    leaf id { type string; } leaf act { type string; } anydata blob; } }
  container opt { presence on; leaf a { type string; } }
  container sys { leaf host { type string; } leaf-list dns { type string; ordered-by user; } }
}";

/// The address and the files of one test.
struct Place {
    addr: String,
    dir: PathBuf,
}

impl Place {
    fn new() -> Place {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let name = format!("ydb-storage-{}-{n}", std::process::id());
        let dir = std::env::temp_dir().join(&name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("d.yang"), MODULE).unwrap();
        Place {
            addr: format!("unix-abstract://{name}"),
            dir,
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("running.yaml")
    }

    /// What the file holds: the document of the peer, and the configuration.
    fn saved(&self) -> (String, String) {
        let text = std::fs::read_to_string(self.file()).unwrap_or_default();
        let (head, body) = text.split_once("\n---\n").unwrap_or_default();
        (head.to_owned(), body.to_owned())
    }

    #[track_caller]
    fn saves(&self, what: impl Fn(&str) -> bool) {
        wait(|| what(&self.saved().1), || format!("{:?}", self.saved()));
    }

    /// `running` has the schema, and `plain` has none.
    fn hub(&self, change: impl FnOnce(&mut HubOptions)) -> Hub {
        let mut running = DatastoreSpec::new("running");
        running.schema = Some("d".into());
        let mut options = HubOptions {
            datastores: vec![running, DatastoreSpec::new("plain")],
            schemas: vec![SchemaSpec {
                name: "d".into(),
                files: vec![self.dir.join("d.yang")],
                search: vec![],
            }],
            ..HubOptions::default()
        };
        options.storage.insert("running".into(), "store".into());
        options.storage.insert("plain".into(), "store".into());
        change(&mut options);
        let mut server = HubServer::new(options).unwrap();
        server.listen(&self.addr).unwrap();
        Hub(Some(Worker::new(move || {
            server.run_once(Some(Duration::from_millis(5))).unwrap();
        })))
    }

    fn storage(&self, datastore: &str) -> Result<Storage, ydb::Error> {
        Storage::open(
            &self.addr,
            PeerOptions::new("store"),
            datastore,
            self.file(),
        )
    }

    /// A storage peer that runs until it is dropped, and what it told.
    fn store(&self, datastore: &str) -> (Worker, Arc<Mutex<Vec<String>>>) {
        let mut s = self.storage(datastore).unwrap();
        let told = Arc::new(Mutex::new(Vec::new()));
        let all = told.clone();
        let worker = Worker::new(move || {
            let new = s.serve(Duration::from_millis(5)).unwrap();
            all.lock().unwrap().extend(new);
        });
        (worker, told)
    }

    fn client(&self) -> Client {
        let peer = Peer::connect(&self.addr, PeerOptions::new("ui")).unwrap();
        Client(peer)
    }

    /// An owner of `paths` that gives `data` at each load. It refuses a change with the
    /// text `refuse`. The result has each value that it got in `apply`.
    fn owner(&self, datastore: &str, paths: &[&str], data: &str, refuse: &str) -> Owner {
        let name = paths[0].trim_matches('/').to_owned();
        let mut p = Peer::connect(&self.addr, PeerOptions::new(name.clone())).unwrap();
        let r = Registration {
            more_paths: paths[1..].iter().map(|p| (*p).to_owned()).collect(),
            on_lost: OnLost::Remove,
            group: Some(name),
            ..Registration::owner(0)
        };
        p.register(datastore, paths[0], r).unwrap();
        let applied = Arc::new(Mutex::new(Vec::new()));
        let (all, data, refuse) = (applied.clone(), data.to_owned(), refuse.to_owned());
        let worker = Worker::new(move || {
            for i in p.poll(Duration::from_millis(5)).unwrap() {
                match i {
                    Incoming::Get(g) => p.respond_get(&g, Some(&data)).unwrap(),
                    Incoming::Apply(c) => {
                        let text: String = c
                            .changes
                            .iter()
                            .map(|d| {
                                let new = d.new.clone().unwrap_or("-".into());
                                format!("{}={} ", d.path, new.trim().replace('\n', ","))
                            })
                            .collect();
                        if !refuse.is_empty() && text.contains(&refuse) {
                            let m = "this owner refuses it";
                            p.respond_error(&c.request, "invalid", m).unwrap();
                            continue;
                        }
                        all.lock().unwrap().push(text.trim().to_owned());
                        p.respond(&c.request, None).unwrap();
                    }
                    _ => {}
                }
            }
        });
        Owner {
            _worker: worker,
            applied,
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A thread that does one thing again and again until it is dropped.
struct Worker {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn new(mut work: impl FnMut() + Send + 'static) -> Worker {
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let thread = std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                work();
            }
        });
        Worker {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let ended = self.thread.take().unwrap().join();
        if !std::thread::panicking() {
            ended.unwrap();
        }
    }
}

struct Hub(#[allow(dead_code)] Option<Worker>);

struct Owner {
    _worker: Worker,
    applied: Arc<Mutex<Vec<String>>>,
}

impl Owner {
    fn applied(&self) -> Vec<String> {
        self.applied.lock().unwrap().clone()
    }
}

#[track_caller]
fn wait(done: impl Fn() -> bool, now: impl Fn() -> String) {
    let end = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < end, "{}", now());
        std::thread::sleep(Duration::from_millis(5));
    }
}

struct Client(Peer);

impl Client {
    fn has(&mut self, datastore: &str, path: &str) -> String {
        let c = self.0.get_nodes(datastore, path, Nodes::All, None).unwrap();
        c.yaml.unwrap_or_default().trim().to_owned()
    }

    #[track_caller]
    fn sees(&mut self, datastore: &str, path: &str, value: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let now = self.has(datastore, path);
            if now == value {
                return;
            }
            assert!(Instant::now() < end, "{path}: {now:?}, not {value:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Write until the hub takes it: the start can be not complete.
    #[track_caller]
    fn puts(&mut self, datastore: &str, path: &str, yaml: &str) {
        let end = Instant::now() + Duration::from_secs(10);
        while let Err(e) = self.0.merge(datastore, path, yaml, false) {
            assert!(Instant::now() < end, "{path}: {e}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

const PORTS: &str = "if: {port: [{name: e0, mtu: 1500, rx: 1}, {name: e1, mtu: 1500, rx: 1}]}";

#[test]
fn a_value_of_a_client_comes_back_after_each_restart() {
    let at = Place::new();
    let hub = at.hub(|_| {});
    let (store, _) = at.store("running");
    let owner = at.owner("running", &["/if"], PORTS, "");
    let mut ui = at.client();
    ui.puts("running", "/if/port[name=e0]/mtu", "9000");
    ui.puts("running", "/sys", "{host: r1, dns: [b, a]}");
    at.saves(|t| t.contains("9000") && t.contains("r1") && t.contains("e1"));
    assert!(!at.saved().1.contains("rx"), "{:?}", at.saved());

    // only the owner: one change makes the difference good
    drop(owner);
    let owner = at.owner("running", &["/if"], PORTS, "");
    wait(|| !owner.applied().is_empty(), || "no apply".into());
    ui.sees("running", "/if/port[name=e0]/mtu", "9000");
    assert_eq!(owner.applied().len(), 1, "{:?}", owner.applied());
    assert!(owner.applied()[0].ends_with("mtu=9000"));

    // only the storage peer
    drop(store);
    let (store, _) = at.store("running");
    ui.puts("running", "/if/port[name=e1]/mtu", "8000");
    at.saves(|t| t.contains("8000") && t.contains("9000"));
    assert_eq!(owner.applied().len(), 2, "{:?}", owner.applied());

    // all programs
    // the file and the hub have the same names, so nothing differs
    wait(|| at.saved().0.contains("differs: []"), || at.saved().0);
    drop((store, owner, ui, hub));
    let hub = at.hub(|o| {
        o.owners = vec![OwnerSpec {
            group: "if".into(),
            datastore: "running".into(),
            paths: vec!["/if".into()],
        }];
    });
    let (_store, told) = at.store("running");
    let owner = at.owner("running", &["/if"], PORTS, "");
    let mut ui = at.client();
    ui.sees("running", "/sys/dns", "- b\n- a");
    ui.sees("running", "/if/port[name=e0]/mtu", "9000");
    ui.sees("running", "/if/port[name=e1]/mtu", "8000");
    assert_eq!(owner.applied().len(), 1, "{:?}", owner.applied());
    assert_eq!(*told.lock().unwrap(), Vec::<String>::new());

    // only the hub: the storage peer connects again
    drop((owner, ui, hub));
    let _hub = at.hub(|_| {});
    let mut ui = at.client();
    ui.sees("running", "/sys/host", "r1");
    let _owner = at.owner("running", &["/if"], PORTS, "");
    ui.sees("running", "/if/port[name=e1]/mtu", "8000");
}

#[test]
fn a_node_that_a_client_removed_does_not_come_back() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    let _store = at.store("running");
    let ids = "vlan: {id: [{vid: 1, text: a}, {vid: 2, text: b}]}";
    let owner = at.owner("running", &["/vlan"], ids, "");
    let mut ui = at.client();
    ui.puts("running", "/sys/host", "r1");
    // the path is open after the load
    ui.sees("running", "/vlan/id[vid=2]/text", "b");
    ui.0.remove("running", "/vlan/id[vid=2]").unwrap();
    at.saves(|t| t.contains("text: a") && !t.contains("text: b"));
    drop(owner);
    let owner = at.owner("running", &["/vlan"], ids, "");
    wait(|| !owner.applied().is_empty(), || "no apply".into());
    ui.sees("running", "/vlan", "id:\n  - text: a\n    vid: 1");
}

#[test]
fn a_new_owner_keeps_its_values() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    let _store = at.store("running");
    let mut ui = at.client();
    ui.puts("running", "/sys/host", "r1");
    // the configuration has a value at the path already: this one stays
    ui.puts("running", "/if/port[name=e0]/mtu", "9000");
    at.saves(|t| t.contains("9000"));
    let owner = at.owner("running", &["/if"], PORTS, "");
    ui.puts("running", "/if/port[name=e0]/mtu", "8000");
    at.saves(|t| t.contains("8000") && t.contains("e1"));
    ui.sees("running", "/if/port[name=e1]/mtu", "1500");
    // the next load finds a known owner
    drop(owner);
    let more = PORTS.replace("{name: e1,", "{name: e2, mtu: 1}, {name: e1,");
    let _owner = at.owner("running", &["/if"], &more, "");
    ui.sees("running", "/if/port[name=e0]/mtu", "8000");
    ui.sees("running", "/if/port[name=e2]/mtu", "");
}

#[test]
fn a_refused_restore_goes_in_by_owner() {
    let at = Place::new();
    let hub = at.hub(|_| {});
    let (store, _) = at.store("running");
    let a = at.owner("running", &["/if"], PORTS, "");
    let b = at.owner("running", &["/vlan"], "vlan: {id: [{vid: 1}]}", "");
    let mut ui = at.client();
    ui.puts("running", "/if/port[name=e0]/mtu", "9000");
    ui.puts("running", "/vlan/id[vid=1]/text", "blue");
    ui.puts("running", "/sys/host", "r1");
    at.saves(|t| t.contains("9000") && t.contains("blue") && t.contains("r1"));
    drop((store, a, b, ui, hub));

    let _hub = at.hub(|_| {});
    let _a = at.owner("running", &["/if"], PORTS, "");
    let b = at.owner("running", &["/vlan"], "vlan: {id: [{vid: 1}]}", "blue");
    std::thread::sleep(Duration::from_millis(50));
    let (store, told) = at.store("running");
    let mut ui = at.client();
    ui.sees("running", "/if/port[name=e0]/mtu", "9000");
    ui.sees("running", "/sys/host", "r1");
    let refused =
        |t: &String| t.contains("vlan/id[vid=1]/text") && t.contains("this owner refuses it");
    wait(
        || told.lock().unwrap().iter().any(refused),
        || format!("{:?}", told.lock().unwrap()),
    );
    ui.sees("running", "/vlan/id[vid=1]/text", "");
    assert!(at.saved().1.contains("blue"), "{:?}", at.saved());
    // the file knows that the hub does not have it, also for the next storage peer
    wait(|| at.saved().0.contains("vid=1]"), || at.saved().0);
    drop(store);
    let (_store, _) = at.store("running");
    ui.puts("running", "/sys/host", "r2");
    at.saves(|t| t.contains("r2") && t.contains("blue"));
    // the next load tries again
    drop(b);
    let _b = at.owner("running", &["/vlan"], "vlan: {id: [{vid: 1}]}", "");
    ui.sees("running", "/vlan/id[vid=1]/text", "blue");
}

#[test]
fn changes_without_the_storage_peer_are_saved_when_it_comes_back() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    let (store, _) = at.store("running");
    let a = at.owner("running", &["/if"], PORTS, "");
    let _b = at.owner("running", &["/vlan"], "vlan: {id: [{vid: 1}]}", "");
    let mut ui = at.client();
    ui.puts("running", "/if/port[name=e0]/mtu", "9000");
    ui.puts("running", "/vlan/id[vid=1]/text", "blue");
    at.saves(|t| t.contains("9000") && t.contains("blue"));
    drop(store);
    // `/vlan` has the same load, so the hub is right. `/if` loaded again: the file is.
    ui.puts("running", "/vlan/id[vid=1]/text", "red");
    ui.puts("running", "/sys/host", "r2");
    drop(a);
    let a = at.owner("running", &["/if"], PORTS, "");
    ui.sees("running", "/if/port[name=e0]/mtu", "1500");
    let (store, _) = at.store("running");
    at.saves(|t| t.contains("red") && t.contains("r2") && t.contains("9000"));
    ui.sees("running", "/if/port[name=e0]/mtu", "9000");
    ui.sees("running", "/vlan/id[vid=1]/text", "red");
    drop((store, a));
}

#[test]
fn the_file_keeps_the_data_of_an_owner_that_is_away() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    let (store, _) = at.store("plain");
    let a = at.owner("plain", &["/a"], "a: {x: 1, z: 1}", "");
    let mut ui = at.client();
    ui.puts("plain", "/a/x", "9");
    ui.puts("plain", "/b", "1");
    at.saves(|t| t.contains("x: 9") && t.contains("z: 1"));
    // the data goes away with its owner (`on_lost: remove`), here without the storage peer
    drop(store);
    drop(a);
    ui.sees("plain", "/a", "");
    let (store, _) = at.store("plain");
    ui.puts("plain", "/b", "2");
    at.saves(|t| t.contains("b: 2") && t.contains("x: 9"));
    // and here with it
    let a = at.owner("plain", &["/a"], "a: {x: 1, z: 1}", "");
    ui.sees("plain", "/a/x", "9");
    drop(a);
    ui.sees("plain", "/a", "");
    ui.puts("plain", "/b", "3");
    at.saves(|t| t.contains("b: 3") && t.contains("x: 9"));
    drop(store);
}

#[test]
fn a_datastore_without_a_schema_is_saved_with_all_its_data() {
    let at = Place::new();
    let hub = at.hub(|_| {});
    let (store, _) = at.store("plain");
    let mut ui = at.client();
    ui.puts(
        "plain",
        "/a",
        "!ydb!list:name [{name: x, rx: 1}, {name: z}]",
    );
    ui.puts("plain", "/b/c", "{}");
    ui.puts("plain", "/n", "'a: b'");
    ui.puts("plain", "/a[name=x]/rx", "2");
    at.saves(|t| t.contains("rx: 2") && t.contains("a: b"));
    drop((store, ui, hub));
    let _hub = at.hub(|_| {});
    let _store = at.store("plain");
    let mut ui = at.client();
    ui.sees("plain", "/n", "\"a: b\"");
    ui.sees("plain", "/b/c", "{}");
    // the tag of the list came back: a merge finds the entry by its key
    ui.puts("plain", "/a", "[{name: x, rx: 3}]");
    ui.sees("plain", "/a[name=x]/rx", "3");
    ui.sees("plain", "/a[name=z]/name", "z");
}

#[test]
fn a_lock_delays_the_restore() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    let _store = at.store("running");
    let owner = at.owner("running", &["/if"], PORTS, "");
    let mut ui = at.client();
    ui.puts("running", "/if/port[name=e0]/mtu", "9000");
    at.saves(|t| t.contains("9000"));
    ui.0.lock("running").unwrap();
    drop(owner);
    let owner = at.owner("running", &["/if"], PORTS, "");
    ui.sees("running", "/if/port[name=e0]/mtu", "1500");
    ui.0.merge("running", "/if/port[name=e1]/mtu", "8000", false)
        .unwrap();
    std::thread::sleep(Duration::from_millis(50));
    ui.sees("running", "/if/port[name=e0]/mtu", "1500");
    ui.0.unlock("running").unwrap();
    ui.sees("running", "/if/port[name=e0]/mtu", "9000");
    ui.sees("running", "/if/port[name=e1]/mtu", "8000");
    assert_eq!(owner.applied().len(), 2, "{:?}", owner.applied());
}

#[test]
fn a_bad_file_stops_the_storage_peer_and_stays() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    for bad in [
        "a: b\n",
        "datastore: plain\nrun: x\n---\nif: {}\n",
        "datastore: running\n---\nif: {}\n",
        "datastore: running\nrun: x\nowners: 1\n---\nif: {}\n",
        "datastore: running\nrun: x\n---\n- a\n",
        "datastore: running\nrun: x\n---\nif: {a\n",
        "",
    ] {
        std::fs::write(at.file(), bad).unwrap();
        let e = at.storage("running").err().expect(bad);
        assert!(e.to_string().contains("running.yaml"), "{bad:?}: {e}");
        assert_eq!(std::fs::read_to_string(at.file()).unwrap(), bad);
    }
    std::fs::remove_file(at.file()).unwrap();
    assert!(at.storage("none").is_err());
    let _one = at.storage("running").unwrap();
    let e = at.storage("running").err().unwrap();
    assert!(e.to_string().contains("in use"), "{e}");
}

#[test]
fn a_write_that_fails_is_tried_again() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    // the temporary file cannot be made
    let block = at.dir.join("running.yaml.new");
    std::fs::create_dir(&block).unwrap();
    let (_store, told) = at.store("running");
    let mut ui = at.client();
    ui.puts("running", "/sys/host", "r1");
    let failed = |t: &String| t.contains("running.yaml");
    wait(
        || told.lock().unwrap().iter().any(failed),
        || format!("{:?}", told.lock().unwrap()),
    );
    assert!(!at.file().exists());
    std::fs::remove_dir(&block).unwrap();
    at.saves(|t| t.contains("r1"));
}

#[test]
fn a_container_with_presence_comes_back() {
    let at = Place::new();
    let hub = at.hub(|_| {});
    let (store, _) = at.store("running");
    let mut ui = at.client();
    ui.puts("running", "/opt", "{}");
    at.saves(|t| t.contains("opt"));
    drop((store, ui, hub));
    let _hub = at.hub(|_| {});
    let (_store, told) = at.store("running");
    let mut ui = at.client();
    ui.sees("running", "/opt", "{}");
    assert_eq!(*told.lock().unwrap(), Vec::<String>::new());
    ui.0.remove("running", "/opt").unwrap();
    at.saves(|t| !t.contains("opt"));
}

/// Call `s` until `done` is true. The result is what it told.
#[track_caller]
fn serve_until(s: &mut Storage, done: impl Fn() -> bool) -> Vec<String> {
    let end = Instant::now() + Duration::from_secs(10);
    let mut told = Vec::new();
    while !done() {
        assert!(Instant::now() < end, "{told:?}");
        told.extend(s.serve(Duration::from_millis(5)).unwrap());
    }
    told
}

#[test]
fn a_saved_node_that_the_schema_does_not_have_is_told() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    let text = "datastore: running\nrun: old\n---\n\
                'd:aaa': 1\n\
                'd:if': {port: !<tag:github.com/neoul/ydb-rs/list:name> [{name: e0, mtu: 9000}]}\n";
    std::fs::write(at.file(), text).unwrap();
    let _owner = at.owner("running", &["/if"], PORTS, "");
    std::thread::sleep(Duration::from_millis(50));
    let (_store, told) = at.store("running");
    let bad = |t: &String| t.contains("/d:aaa");
    wait(
        || told.lock().unwrap().iter().any(bad),
        || format!("{:?}", told.lock().unwrap()),
    );
    // the part of the owner goes in
    at.client().sees("running", "/if/port[name=e0]/mtu", "9000");
}

#[test]
fn a_change_right_before_the_end_of_the_hub_is_saved() {
    let at = Place::new();
    let hub = at.hub(|_| {});
    let mut s = at.storage("running").unwrap();
    let mut ui = at.client();
    serve_until(&mut s, || at.file().exists());
    ui.puts("running", "/sys/host", "r9");
    drop((ui, hub));
    // the change and the loss come together
    s.serve(Duration::from_secs(1)).unwrap();
    assert!(at.saved().1.contains("r9"), "{:?}", at.saved());
}

#[test]
fn the_order_of_a_list_that_a_user_orders_comes_back() {
    let at = Place::new();
    let hub = at.hub(|_| {});
    let (store, _) = at.store("running");
    let mut ui = at.client();
    ui.puts("running", "/acl/rule[id=b]/act", "drop");
    ui.puts("running", "/acl/rule[id=a]/act", "pass");
    ui.puts("running", "/sys/dns", "[w]");
    ui.puts("running", "/sys/dns", "[v]");
    let order = ui.has("running", "/acl");
    assert!(order.find("id: b") < order.find("id: a"), "{order}");
    let dns = ui.has("running", "/sys/dns");
    at.saves(|t| t.contains("pass") && t.contains("- v"));
    drop((store, ui, hub));
    let _hub = at.hub(|_| {});
    let _store = at.store("running");
    let mut ui = at.client();
    ui.sees("running", "/sys/dns", &dns);
    assert_eq!(ui.has("running", "/acl"), order);
}

#[test]
fn the_storage_peer_sleeps_while_the_start_is_not_complete() {
    let at = Place::new();
    let _hub = at.hub(|o| {
        o.owners = vec![OwnerSpec {
            group: "vlan".into(),
            datastore: "running".into(),
            paths: vec!["/vlan".into()],
        }];
    });
    let mut s = at.storage("running").unwrap();
    let _owner = at.owner("running", &["/if"], PORTS, "");
    let end = Instant::now() + Duration::from_millis(500);
    let mut calls = 0;
    while Instant::now() < end {
        s.serve(Duration::from_millis(50)).unwrap();
        calls += 1;
    }
    assert!(calls < 50, "{calls} calls");
}

#[test]
fn a_change_at_a_refused_value_of_another_shape_is_saved() {
    let at = Place::new();
    let _hub = at.hub(|_| {});
    let text = "datastore: plain\nrun: old\n---\na: [1, 2]\nb: 1\n";
    std::fs::write(at.file(), text).unwrap();
    let _owner = at.owner("plain", &["/a"], "a: {x: 1, z: 1}", "1,");
    std::thread::sleep(Duration::from_millis(50));
    let (_store, told) = at.store("plain");
    let refused = |t: &String| t.contains("refuses");
    wait(
        || told.lock().unwrap().iter().any(refused),
        || format!("{:?}", told.lock().unwrap()),
    );
    let mut ui = at.client();
    ui.puts("plain", "/a/x", "2");
    // the node of the hub is the wanted one now, and the other nodes stay
    at.saves(|t| t.contains("x: 2") && t.contains("z: 1") && t.contains("b: 1"));
}

#[test]
fn the_file_is_for_its_owner_only_and_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt;
    let at = Place::new();
    let _hub = at.hub(|_| {});
    let _store = at.store("running");
    let mut ui = at.client();
    let mode = || at.file().metadata().unwrap().permissions().mode() & 0o777;
    ui.puts("running", "/sys/host", "r1");
    at.saves(|t| t.contains("r1"));
    assert_eq!(mode(), 0o600);
    std::fs::set_permissions(at.file(), PermissionsExt::from_mode(0o640)).unwrap();
    ui.puts("running", "/sys/host", "r2");
    at.saves(|t| t.contains("r2"));
    assert_eq!(mode(), 0o640);
}

#[test]
fn a_configuration_above_the_size_of_a_message_is_told() {
    let at = Place::new();
    let _hub = at.hub(|o| o.max_frame = 4096);
    let mut s = at.storage("running").unwrap();
    let mut ui = at.client();
    let told = serve_until(&mut s, || at.file().exists());
    assert_eq!(told, [""; 0]);
    let long = "x".repeat(1500);
    for id in ["1", "2", "3"] {
        ui.puts("running", &format!("/vlan/id[vid={id}]/text"), &long);
    }
    let told = serve_until(&mut s, || at.saved().1.matches(&long).count() == 3);
    let told: Vec<_> = told.iter().filter(|t| t.contains("max_frame")).collect();
    assert_eq!(told.len(), 1, "{told:?}");
}

#[test]
fn the_configuration_after_many_changes_comes_back() {
    let running: &[(&str, &[&str])] = &[
        ("/acl/rule[id=b]/act", &["x", "y"]),
        ("/acl/rule/a/act", &["x", "y"]),
        ("/acl/rule[id=c]", &["''", "{act: z}"]),
        ("/acl/rule", &["[{id: e, act: q}, {id: a}]"]),
        ("/acl", &["{rule: [{id: d, act: q}]}"]),
        ("/sys/dns", &["[p, q]", "[r]", "[q]"]),
        ("/sys/dns[.=s]", &["s", "''", "t"]),
        ("/sys/dns[0]", &["t", "u"]),
        ("/sys/dns/0", &["v"]),
        ("/acl/rule[id=a]/blob", &["{x: [p, q]}", "{x: [r], y: 1}"]),
        ("/acl/rule[id=a]/blob/x[0]", &["s"]),
        ("/acl/rule[id=a]/blob/x/1", &["t", "{z: 1}"]),
        ("/sys", &["{host: h, dns: [w]}"]),
        ("/opt", &["{}", "{a: b}"]),
        ("/if/port[name=e0]/mtu", &["1", "2"]),
        ("/", &["{vlan: {id: [{vid: 3, text: t}]}, sys: {host: i}}"]),
    ];
    let plain: &[(&str, &[&str])] = &[
        ("/a", &["{x: 1}", "[1, 2]", "[{b: 1}]", "7"]),
        ("/a/x", &["1", "{y: [1]}"]),
        ("/a[0]", &["5", "{b: 2}"]),
        ("/a/1", &["6"]),
        ("/a[0]/b", &["7"]),
        ("/a[-1]", &["8"]),
        ("/l", &["!ydb!user-list:k [{k: b}, {k: a, v: [1]}]"]),
        ("/l[k=c]/v", &["[2]", "3"]),
        ("/m[k=c]/v", &["1", "[{d: 1}]"]),
        ("/", &["{a: [9], n: {o: {}}}", "{l: 1}"]),
    ];
    for (datastore, places) in [("running", running), ("plain", plain)] {
        for seed in 1..=24u64 {
            let mut state = seed;
            let mut pick = |n: usize| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 33) as usize % n
            };
            let at = Place::new();
            let hub = at.hub(|_| {});
            let (store, _) = at.store(datastore);
            let mut ui = at.client();
            ui.puts(
                datastore,
                "/",
                if datastore == "running" {
                    "{sys: {host: a}}"
                } else {
                    "{n: 1}"
                },
            );
            let mut done = Vec::new();
            for _ in 0..80 {
                let mut one = |edits: &mut Vec<ydb::Edit>| {
                    let (path, values) = places[pick(places.len())];
                    let value = values[pick(values.len())];
                    edits.push(match pick(6) {
                        0 | 1 if path != "/" => ydb::Edit::remove(path),
                        2 if path != "/" => ydb::Edit::replace(path, value),
                        _ => ydb::Edit::merge(path, value),
                    });
                };
                let mut edits = Vec::new();
                one(&mut edits);
                one(&mut edits);
                // most edits have one entry
                edits.truncate(1 + usize::from(done.len() % 4 == 0));
                let result = ui.0.edit(datastore, &edits, false);
                done.push((edits, result.is_ok()));
            }
            assert!(done.iter().filter(|d| d.1).count() > 30, "{done:?}");
            ui.0.merge(
                datastore,
                "/",
                if datastore == "running" {
                    "{sys: {host: end}}"
                } else {
                    "{end: 1}"
                },
                false,
            )
            .unwrap();
            // a name with its module and one without it are the same name
            let content = |ui: &mut Client| {
                let all = ui.has(datastore, "/");
                let names = all.lines().map(|l| l.strip_prefix("d:").unwrap_or(l));
                // The hub can have a value of `dns` two times. The file has it one time.
                let mut dns = None;
                let names = names.filter(|l| {
                    if !l.starts_with("    - ") {
                        dns = (*l == "  dns:").then(std::collections::HashSet::new);
                    }
                    dns.as_mut()
                        .is_none_or(|values| values.insert(l.to_string()))
                });
                names.collect::<Vec<_>>().join("\n")
            };
            let all = content(&mut ui);
            at.saves(|t| t.contains("end"));
            drop((store, ui, hub));
            let _hub = at.hub(|_| {});
            let (_store, told) = at.store(datastore);
            let mut ui = at.client();
            let last = if datastore == "running" {
                ("/sys/host", "end")
            } else {
                ("/end", "1")
            };
            ui.sees(datastore, last.0, last.1);
            assert_eq!(content(&mut ui), all, "{seed} {done:?}");
            assert_eq!(*told.lock().unwrap(), Vec::<String>::new());
        }
    }
}
