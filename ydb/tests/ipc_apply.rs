//! The owners of a path examine and apply a change, through a real hub
//! (docs/transaction-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    ChangeTrees, DatastoreSpec, DeltaOp, Edit, EditOptions, Error, Handle, HubOptions, HubServer,
    Incoming, IncomingChange, Peer, PeerOptions, Registration, SchemaSpec,
};

mod support;
use support::own;

static N: AtomicUsize = AtomicUsize::new(0);

const MODULE: &str = r#"
module pair {
  namespace "urn:pair";
  prefix p;
  container ports {
    list port {
      key name;
      leaf name { type string; }
      leaf mtu { type uint16; }
      container ssh { presence "the port has ssh"; leaf port { type uint16; } }
      container opt { leaf x { type uint8; } }
    }
  }
}
"#;

/// A hub with `running` and its candidate. The owners have `txn_timeout_ms` for a change.
fn options(txn_timeout_ms: u64) -> HubOptions {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-apply-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pair.yang");
    std::fs::write(&file, MODULE).unwrap();
    let config = |name: &str| DatastoreSpec {
        schema: Some("sys".into()),
        content: Some("config".into()),
        ..DatastoreSpec::new(name)
    };
    HubOptions {
        schemas: vec![SchemaSpec {
            name: "sys".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores: vec![
            config("running"),
            DatastoreSpec {
                commit_to: Some("running".into()),
                ..config("candidate")
            },
        ],
        txn_timeout_ms,
        ..HubOptions::default()
    }
}

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start() -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-apply-{}-{n}", std::process::id());
        Hub::at(&addr, options(4000))
    }

    fn at(addr: &str, options: HubOptions) -> Hub {
        let mut server = HubServer::new(options).unwrap();
        server.listen(addr).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let thread = std::thread::spawn(move || {
            while !s2.load(Ordering::SeqCst) {
                server.run_once(Some(Duration::from_millis(10))).unwrap();
            }
        });
        Hub {
            addr: addr.to_owned(),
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

fn code<T: std::fmt::Debug>(r: Result<T, Error>) -> String {
    match r {
        Err(Error::Remote { code, .. }) => code,
        other => panic!("no error of the hub: {other:?}"),
    }
}

/// What an owner got: `check` or `apply`, the request, and the two trees of the change if
/// the owner keeps the data of its paths.
type Got = (&'static str, IncomingChange, Option<ChangeTrees>);
type Seen = Arc<Mutex<Vec<Got>>>;

/// A program that owns `/ports` of `running` in its own thread.
struct Owner {
    seen: Seen,
    reg: u64,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// The answer of an owner to a request: `Err` has the code and the message.
type Answer = Result<(), (&'static str, &'static str)>;

impl Owner {
    /// Start an owner with `handles` and `priority`. It waits `slow` before each answer,
    /// and `answer` gives the answer.
    fn start(
        addr: &str,
        name: &str,
        handles: &[Handle],
        priority: i64,
        slow: Duration,
        answer: impl Fn(&IncomingChange) -> Answer + Send + 'static,
    ) -> Owner {
        Owner::start_at(addr, name, &["/ports"], handles, priority, slow, answer)
    }

    /// [`Owner::start`] for an owner of `paths`.
    fn start_at(
        addr: &str,
        name: &str,
        paths: &[&str],
        handles: &[Handle],
        priority: i64,
        slow: Duration,
        answer: impl Fn(&IncomingChange) -> Answer + Send + 'static,
    ) -> Owner {
        Owner::start_in(
            addr, name, "running", paths, handles, priority, slow, answer,
        )
    }

    /// [`Owner::start_at`] for an owner in `datastore`.
    #[allow(clippy::too_many_arguments)]
    fn start_in(
        addr: &str,
        name: &str,
        datastore: &str,
        paths: &[&str],
        handles: &[Handle],
        priority: i64,
        slow: Duration,
        answer: impl Fn(&IncomingChange) -> Answer + Send + 'static,
    ) -> Owner {
        let datastore = datastore.to_owned();
        let paths: Vec<String> = paths.iter().map(|p| (*p).to_owned()).collect();
        let seen: Seen = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, is_ready) = mpsc::channel();
        let (addr, name) = (addr.to_owned(), name.to_owned());
        let (seen2, stop2, handles) = (seen.clone(), stop.clone(), handles.to_vec());
        let thread = std::thread::spawn(move || {
            let options = PeerOptions {
                reconnect: true,
                ..PeerOptions::new(&name)
            };
            let mut p = Peer::connect(&addr, options).unwrap();
            let registration = Registration {
                handles,
                more_paths: paths[1..].to_vec(),
                ..Registration::owner(priority)
            };
            let reg = p.register(&datastore, &paths[0], registration).unwrap();
            let mut ready = Some(ready);
            while !stop2.load(Ordering::SeqCst) {
                for i in p.poll(Duration::from_millis(10)).unwrap_or_default() {
                    let (kind, change) = match i {
                        Incoming::Check(c) => ("check", c),
                        Incoming::Apply(c) => ("apply", c),
                        // the system of the owner has the data of the hub
                        Incoming::Get(get) => {
                            let now = p.get(&datastore, "/").unwrap();
                            p.respond_get(&get, now.yaml.as_deref()).unwrap();
                            continue;
                        }
                        // the path is open for the other peers now
                        Incoming::Loaded { error, .. } => {
                            assert_eq!(error, None);
                            if let Some(ready) = ready.take() {
                                ready.send(reg).unwrap();
                            }
                            continue;
                        }
                        _ => continue,
                    };
                    let trees = p.trees(&change).ok();
                    seen2.lock().unwrap().push((kind, change.clone(), trees));
                    std::thread::sleep(slow);
                    let _ = match answer(&change) {
                        Ok(()) => p.respond(&change.request, None),
                        Err((code, message)) => p.respond_error(&change.request, code, message),
                    };
                }
            }
        });
        let reg = is_ready.recv_timeout(Duration::from_secs(10)).unwrap();
        Owner {
            seen,
            reg,
            stop,
            thread: Some(thread),
        }
    }

    /// An owner that applies and answers `ok`.
    fn applier(addr: &str, name: &str) -> Owner {
        Owner::start(addr, name, &[], 0, Duration::ZERO, |_| Ok(()))
    }

    /// What the owner got until now.
    fn seen(&self) -> Vec<Got> {
        self.seen.lock().unwrap().clone()
    }

    /// Wait until the owner got `n` requests.
    #[track_caller]
    fn wait_for(&self, n: usize) -> Vec<Got> {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            let seen = self.seen();
            if seen.len() >= n {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the owner got only {:?}", self.seen());
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Each entry of `c`: the operation, the path, the old and the new value without the
/// line end.
fn entries(c: &IncomingChange) -> Vec<(DeltaOp, String, Option<String>, Option<String>)> {
    let text = |v: &Option<String>| v.as_ref().map(|s| s.trim_end().to_owned());
    let all = c.changes.iter();
    all.map(|d| (d.op, d.path.clone(), text(&d.old), text(&d.new)))
        .collect()
}

fn mtu(p: &mut Peer, datastore: &str) -> Option<String> {
    let got = p.get(datastore, "/ports/port[name=p1]/mtu").unwrap();
    got.yaml.map(|y| y.trim_end().to_owned())
}

/// `yaml` as JSON, so that two texts of the same data are equal.
fn json(yaml: &str) -> impl PartialEq + std::fmt::Debug {
    ydb::Node::from_yaml(yaml).unwrap().to_json()
}

const P1_MTU: &str = "/pair:ports/port[name=p1]/mtu";

#[test]
fn an_owner_gets_the_list_of_differences_and_the_two_trees_of_its_paths() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    ui.merge("running", "/ports/port[name=p1]", "mtu: 1500", false)
        .unwrap();
    let slow = Duration::from_millis(150);
    let owner = Owner::start(&hub.addr, "fwd", &[], 0, slow, |_| Ok(()));
    let start = Instant::now();
    ui.merge("running", "/ports/port[name=p1]/mtu", "9000", false)
        .unwrap();
    assert!(start.elapsed() >= slow, "the edit did not wait");
    let seen = owner.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let (kind, change, trees) = &seen[0];
    assert_eq!(*kind, "apply");
    // all the data of the path of the registration, before and after, from the root
    let trees = trees.as_ref().unwrap();
    let (old, new) = (trees.old.as_deref().unwrap(), trees.new.as_deref().unwrap());
    assert!(!old.contains('!') && !new.contains('!'), "{old}{new}");
    assert_eq!(json(old), json("ports: {port: [{mtu: 1500, name: p1}]}"));
    assert_eq!(json(new), json("ports: {port: [{mtu: 9000, name: p1}]}"));
    assert_eq!(change.request.reg, owner.reg);
    assert_eq!(change.request.datastore, "running");
    let want = (
        DeltaOp::Modified,
        P1_MTU.to_owned(),
        Some("1500".to_owned()),
        Some("9000".to_owned()),
    );
    assert_eq!(entries(change), vec![want]);
    assert_eq!(mtu(&mut ui, "running").as_deref(), Some("9000"));
}

#[test]
fn an_error_of_an_applier_is_the_error_of_the_edit_and_the_data_stays() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    let refuse = |_: &IncomingChange| Err(("invalid", "the port has no such mtu"));
    let owner = Owner::start(&hub.addr, "fwd", &[], 0, Duration::ZERO, refuse);
    let e = ui
        .merge("running", "/ports/port[name=p1]", "mtu: 1500", false)
        .unwrap_err();
    assert!(e.to_string().contains("the port has no such mtu"), "{e}");
    assert_eq!(code(Err::<(), _>(e)), "invalid");
    assert_eq!(mtu(&mut ui, "running"), None);
    // the owner refused, so it does not take the change back
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(owner.seen().len(), 1);
}

#[test]
fn a_change_that_the_hub_takes_back_comes_as_an_apply_the_other_way() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    ui.merge("running", "/ports/port[name=p1]", "mtu: 1500", false)
        .unwrap();
    let ok = |_: &IncomingChange| Ok(());
    let refuse = |_: &IncomingChange| Err(("invalid", "no"));
    let apply = [];
    // one path has one owner, so each owner has its entries
    let two = ["/ports/port[name=p1]", "/ports/port[name=p2]"];
    let (addr, zero) = (&hub.addr, Duration::ZERO);
    let high = Owner::start_at(addr, "high", &two, &apply, 10, zero, ok);
    let three = ["/ports/port[name=p3]"];
    let _low = Owner::start_at(addr, "low", &three, &apply, 1, zero, refuse);
    let edits = [
        Edit::merge("/ports/port[name=p1]/mtu", "9000"),
        Edit::merge("/ports/port[name=p2]", "mtu: 1400"),
        Edit::merge("/ports/port[name=p3]", "mtu: 1300"),
    ];
    let r = ui.edit("running", &edits, false);
    assert_eq!(code(r), "invalid");
    let seen = high.wait_for(2);
    let (first, back) = (&seen[0].1, &seen[1].1);
    assert_eq!((seen[0].0, seen[1].0), ("apply", "apply"));
    assert!(!first.back && back.back, "{seen:?}");
    // the two trees of the change the other way
    let (was, now) = (seen[0].2.as_ref().unwrap(), seen[1].2.as_ref().unwrap());
    assert_eq!((&now.old, &now.new), (&was.new, &was.old), "{seen:?}");
    let (old, new) = (was.old.as_deref().unwrap(), was.new.as_deref().unwrap());
    assert_eq!(json(old), json("ports: {port: [{mtu: 1500, name: p1}]}"));
    let both = "ports: {port: [{mtu: 9000, name: p1}, {mtu: 1400, name: p2}]}";
    assert_eq!(json(new), json(both));
    assert_ne!(first.request.id, back.request.id);
    let applied = entries(first);
    let p2 = "/pair:ports/port[name=p2]".to_owned();
    assert_eq!(applied.len(), 2, "{applied:?}");
    assert_eq!(
        applied[0],
        (
            DeltaOp::Modified,
            P1_MTU.to_owned(),
            Some("1500".into()),
            Some("9000".into())
        )
    );
    assert_eq!((applied[1].0, &applied[1].1), (DeltaOp::Created, &p2));
    // the differences the other way: the entry that deletes first
    let reverted = entries(back);
    assert_eq!(reverted.len(), 2, "{reverted:?}");
    assert_eq!((reverted[0].0, &reverted[0].1), (DeltaOp::Deleted, &p2));
    assert_eq!(reverted[0].2, applied[1].3);
    assert_eq!(reverted[0].3, None);
    assert_eq!(
        reverted[1],
        (
            DeltaOp::Modified,
            P1_MTU.to_owned(),
            Some("9000".into()),
            Some("1500".into())
        )
    );
    assert_eq!(mtu(&mut ui, "running").as_deref(), Some("1500"));
}

#[test]
fn a_checker_refuses_and_no_owner_applies() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    let refuse = |c: &IncomingChange| match entries(c)[0].3.as_deref() {
        Some("9999") => Err(("invalid", "too large")),
        _ => Ok(()),
    };
    let (check, apply) = ([Handle::Check], []);
    let (addr, zero) = (&hub.addr, Duration::ZERO);
    let one = ["/ports/port[name=p1]"];
    let judge = Owner::start_at(addr, "judge", &one, &check, 0, zero, refuse);
    let two = ["/ports/port[name=p2]"];
    let fwd = Owner::start_at(addr, "fwd", &two, &apply, 0, zero, |_| Ok(()));
    let both = |mtu: &str| {
        [
            Edit::merge("/ports/port[name=p1]/mtu", mtu),
            Edit::merge("/ports/port[name=p2]/mtu", mtu),
        ]
    };
    // a change that the checker accepts
    ui.edit("running", &both("1500"), false).unwrap();
    assert_eq!(judge.seen()[0].0, "check");
    assert_eq!(fwd.seen().len(), 1);
    // a change that it refuses
    let r = ui.edit("running", &both("9999"), false);
    assert_eq!(code(r), "invalid");
    std::thread::sleep(Duration::from_millis(100));
    // the first change: `check` and `apply`. The second one: `check` only
    let kinds: Vec<&str> = judge.seen().iter().map(|g| g.0).collect();
    assert_eq!(kinds, ["check", "apply", "check"]);
    assert_eq!(fwd.seen().len(), 1, "the other owner was asked");
    assert_eq!(mtu(&mut ui, "running").as_deref(), Some("1500"));
}

#[test]
fn an_applier_is_there_again_after_a_reconnection() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let addr = format!("unix-abstract://ydb-apply-again-{}-{n}", std::process::id());
    let hub = Hub::at(&addr, options(4000));
    let owner = Owner::applier(&addr, "fwd");
    drop(hub);
    let hub = Hub::at(&addr, options(4000));
    // the owner registers again in the new hub: then an edit reaches it
    let end = Instant::now() + Duration::from_secs(10);
    let mut value = 1000;
    while owner.seen().is_empty() {
        assert!(Instant::now() < end, "the owner did not register again");
        std::thread::sleep(Duration::from_millis(50));
        let mut ui = hub.peer("ui");
        value += 1;
        ui.merge(
            "running",
            "/ports/port[name=p1]/mtu",
            &value.to_string(),
            false,
        )
        .unwrap();
    }
    let seen = owner.seen();
    assert_eq!((seen[0].0, seen[0].1.request.reg), ("apply", owner.reg));
}

#[test]
fn an_edit_with_a_long_limit_waits_for_a_slow_applier() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let addr = format!("unix-abstract://ydb-apply-long-{}-{n}", std::process::id());
    let hub = Hub::at(&addr, options(100));
    let slow = Duration::from_millis(500);
    let _owner = Owner::start(&addr, "fwd", &[], 0, slow, |_| Ok(()));
    let mut ui = hub.peer("ui");
    // the time of the hub is too short for this owner
    let r = ui.merge("running", "/ports/port[name=p1]/mtu", "1500", false);
    assert_eq!(code(r), "timeout");
    std::thread::sleep(slow * 2);
    let long = EditOptions {
        timeout: Some(Duration::from_secs(5)),
        ..EditOptions::default()
    };
    let edits = [Edit::merge("/ports/port[name=p1]/mtu", "9000")];
    ui.edit_with("running", &edits, &long).unwrap();
    assert_eq!(mtu(&mut ui, "running").as_deref(), Some("9000"));
    // a commit with a limit
    ui.merge("candidate", "/ports/port[name=p1]/mtu", "1400", false)
        .unwrap();
    ui.commit_within("candidate", Duration::from_secs(5))
        .unwrap();
    assert_eq!(mtu(&mut ui, "running").as_deref(), Some("1400"));
}

#[test]
fn an_edit_with_a_short_limit_is_timeout_and_the_data_stays() {
    let hub = Hub::start();
    let slow = Duration::from_millis(400);
    let owner = Owner::start(&hub.addr, "fwd", &[], 0, slow, |_| Ok(()));
    let mut ui = hub.peer("ui");
    let short = EditOptions {
        timeout: Some(Duration::from_millis(50)),
        ..EditOptions::default()
    };
    let edits = [Edit::merge("/ports/port[name=p1]/mtu", "9000")];
    let start = Instant::now();
    let r = ui.edit_with("running", &edits, &short);
    assert_eq!(code(r), "timeout");
    assert!(start.elapsed() < Duration::from_secs(3));
    assert_eq!(mtu(&mut ui, "running"), None);
    // the owner takes the change back
    let seen = owner.wait_for(2);
    assert!(seen[1].1.back, "{seen:?}");
    // the differences the other way
    let (made, gone) = (entries(&seen[0].1), entries(&seen[1].1));
    assert_eq!((made[0].0, gone[0].0), (DeltaOp::Created, DeltaOp::Deleted));
    assert_eq!(
        (&made[0].1, &made[0].3),
        (&gone[0].1, &gone[0].2),
        "{seen:?}"
    );
    // a commit with a short limit, and a limit that the hub refuses
    std::thread::sleep(slow * 2);
    ui.merge("candidate", "/ports/port[name=p1]/mtu", "1400", false)
        .unwrap();
    let r = ui.commit_within("candidate", Duration::from_millis(50));
    assert_eq!(code(r), "timeout");
    assert_eq!(mtu(&mut ui, "running"), None);
    std::thread::sleep(slow * 2);
    let r = ui.commit_within("candidate", Duration::from_secs(61));
    assert_eq!(code(r), "bad_value");
}

#[test]
fn an_owner_examines_and_applies_a_change_in_a_datastore_without_a_schema() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let addr = format!("unix-abstract://ydb-apply-plain-{}-{n}", std::process::id());
    let hub = Hub::at(&addr, HubOptions::default());
    let mut ui = hub.peer("ui");
    ui.merge("main", "/sys", "mtu: 1500", false).unwrap();
    let handles = [Handle::Check];
    let answer = |c: &IncomingChange| match &c.changes[0].new {
        Some(new) if new.contains("bad") => Err(("invalid", "no")),
        _ => Ok(()),
    };
    let zero = Duration::ZERO;
    let owner = Owner::start_in(&addr, "sysd", "main", &["/sys"], &handles, 0, zero, answer);
    ui.merge("main", "/sys/note", "good", false).unwrap();
    let seen = owner.wait_for(2);
    assert_eq!((seen[0].0, seen[1].0), ("check", "apply"));
    let made = (
        DeltaOp::Created,
        "/sys/note".to_owned(),
        None,
        Some("good".to_owned()),
    );
    assert_eq!(entries(&seen[1].1), [made]);
    let trees = seen[1].2.as_ref().unwrap();
    assert_eq!(trees.old.as_deref(), Some("sys:\n  mtu: 1500\n"));
    assert_eq!(
        trees.new.as_deref(),
        Some("sys:\n  mtu: 1500\n  note: good\n")
    );
    // the owner refuses the change: the datastore keeps its content
    let r = ui.merge("main", "/sys/note", "bad", false);
    assert_eq!(code(r), "invalid");
    let now = ui.get("main", "/sys/note").unwrap();
    assert_eq!(now.yaml.as_deref(), Some("good\n"));
}

#[test]
fn the_trees_have_only_the_data_of_the_paths_of_the_registration() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let addr = format!("unix-abstract://ydb-apply-trees-{}-{n}", std::process::id());
    let hub = Hub::at(&addr, HubOptions::default());
    let mut ui = hub.peer("ui");
    ui.merge(
        "main",
        "/",
        "{a: {c: {x: 1, y: 7}, other: 3}, b: {d: 5, e: 6}}",
        false,
    )
    .unwrap();
    let (apply, zero) = ([], Duration::ZERO);
    let ok = |_: &IncomingChange| Ok(());
    let owner = Owner::start_in(&addr, "o", "main", &["/a/c", "/b/d"], &apply, 0, zero, ok);
    // the same peer program with a second registration does not change the trees
    let _all = Owner::start_in(&addr, "all", "main", &["/"], &apply, 0, zero, ok);
    ui.merge("main", "/", "{a: {c: {x: 2}, other: 4}}", false)
        .unwrap();
    let seen = owner.wait_for(1);
    let made = (
        DeltaOp::Modified,
        "/a/c/x".to_owned(),
        Some("1".to_owned()),
        Some("2".to_owned()),
    );
    assert_eq!(entries(&seen[0].1), [made]);
    // one tree from the root with all the nodes of the two paths, also those that stay
    let trees = seen[0].2.as_ref().unwrap();
    assert_eq!(
        json(trees.old.as_deref().unwrap()),
        json("{a: {c: {x: 1, y: 7}}, b: {d: 5}}")
    );
    assert_eq!(
        json(trees.new.as_deref().unwrap()),
        json("{a: {c: {x: 2, y: 7}}, b: {d: 5}}")
    );
    // a node that goes, and a tree without data
    ui.delete("main", "/b/d").unwrap();
    ui.delete("main", "/a/c").unwrap();
    let seen = owner.wait_for(3);
    let trees = seen[1].2.as_ref().unwrap();
    assert_eq!(
        json(trees.new.as_deref().unwrap()),
        json("{a: {c: {x: 2, y: 7}}}")
    );
    let trees = seen[2].2.as_ref().unwrap();
    assert_eq!(
        json(trees.old.as_deref().unwrap()),
        json("{a: {c: {x: 2, y: 7}}}")
    );
    assert_eq!(trees.new, None);
}

#[test]
fn an_owner_without_the_data_of_its_paths_gets_no_trees() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    let mut p = hub.peer("p");
    let no_copy = Registration {
        handles: vec![],
        local: false,
        ..Registration::owner(0)
    };
    own(&mut p, "running", "/ports", no_copy);
    let edit =
        std::thread::spawn(move || ui.merge("running", "/ports/port[name=p1]/mtu", "9000", false));
    let end = Instant::now() + Duration::from_secs(10);
    let change = loop {
        assert!(Instant::now() < end);
        let got = p.poll(Duration::from_millis(20)).unwrap();
        if let Some(Incoming::Apply(c)) = got.into_iter().next() {
            break c;
        }
    };
    // the list of differences is there, and the trees are not
    assert_eq!(change.changes.len(), 1);
    let none = p.trees(&change);
    assert!(matches!(none, Err(Error::InvalidValue(_))), "{none:?}");
    p.respond(&change.request, None).unwrap();
    edit.join().unwrap().unwrap();
    // a request that has its answer has no trees
    let late = p.trees(&change);
    assert!(matches!(late, Err(Error::InvalidValue(_))), "{late:?}");
}

#[test]
fn the_tree_after_a_change_is_what_the_hub_has_then() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    ui.merge("running", "/ports/port[name=p1]", "mtu: 1500", false)
        .unwrap();
    let owner = Owner::applier(&hub.addr, "fwd");
    let before = ui.get("running", "/").unwrap().yaml.unwrap();
    let edits = [
        Edit::merge("/ports/port[name=p1]/mtu", "9000"),
        Edit::merge("/ports/port[name=p2]", "mtu: 1400"),
    ];
    ui.edit("running", &edits, false).unwrap();
    let after = ui.get("running", "/").unwrap().yaml.unwrap();
    ui.delete("running", "/ports/port[name=p1]").unwrap();
    let last = ui.get("running", "/").unwrap().yaml.unwrap();
    let seen = owner.wait_for(2);
    let (first, second) = (seen[0].2.as_ref().unwrap(), seen[1].2.as_ref().unwrap());
    assert_eq!(json(first.old.as_deref().unwrap()), json(&before));
    assert_eq!(json(first.new.as_deref().unwrap()), json(&after));
    assert_eq!(json(second.old.as_deref().unwrap()), json(&after));
    assert_eq!(json(second.new.as_deref().unwrap()), json(&last));
}

#[test]
fn a_container_with_presence_without_members_is_in_the_trees() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    let owner = Owner::applier(&hub.addr, "fwd");
    let get = |ui: &mut Peer| ui.get("running", "/").unwrap().yaml;
    let mut steps = vec![get(&mut ui)];
    // the change makes the container
    ui.merge("running", "/ports/port[name=p1]", "{ssh: {}}", false)
        .unwrap();
    steps.push(get(&mut ui));
    assert_eq!(
        json(steps[1].as_deref().unwrap()),
        json("ports: {port: [{name: p1, ssh: {}}]}")
    );
    // the container stays, and it is in the data that the owner keeps
    ui.merge("running", "/ports/port[name=p1]/mtu", "1500", false)
        .unwrap();
    steps.push(get(&mut ui));
    // the last member of the container goes: the container stays
    ui.merge("running", "/ports/port[name=p1]/ssh/port", "22", false)
        .unwrap();
    steps.push(get(&mut ui));
    ui.delete("running", "/ports/port[name=p1]/ssh/port")
        .unwrap();
    steps.push(get(&mut ui));
    // a container without presence goes with its last member
    ui.merge("running", "/ports/port[name=p1]/opt/x", "1", false)
        .unwrap();
    steps.push(get(&mut ui));
    ui.delete("running", "/ports/port[name=p1]/opt/x").unwrap();
    // a `get` of the hub shows `opt: {}` here, so the test gives the data
    steps.push(Some(
        "ports: {port: [{name: p1, mtu: 1500, ssh: {}}]}".to_owned(),
    ));
    // the container goes
    ui.delete("running", "/ports/port[name=p1]/ssh").unwrap();
    steps.push(Some("ports: {port: [{name: p1, mtu: 1500}]}".to_owned()));
    let seen = owner.wait_for(7);
    let same = |tree: &Option<String>, hub: &Option<String>, at: usize| {
        let data = |y: &Option<String>| y.as_deref().map(json);
        assert_eq!(data(tree), data(hub), "change {at}: {tree:?} {hub:?}");
        assert!(!tree.as_deref().unwrap_or("").contains('!'), "{tree:?}");
    };
    for (n, got) in seen.iter().enumerate() {
        let trees = got.2.as_ref().unwrap();
        same(&trees.old, &steps[n], n);
        same(&trees.new, &steps[n + 1], n);
    }
    // an owner that comes later has the container in its data
    let late = Owner::start_at(
        &hub.addr,
        "late",
        &["/ports/port[name=*]/ssh"],
        &[],
        0,
        Duration::ZERO,
        |_| Ok(()),
    );
    ui.merge("running", "/ports/port[name=p1]", "{ssh: {}}", false)
        .unwrap();
    ui.merge("running", "/ports/port[name=p1]/ssh/port", "22", false)
        .unwrap();
    let seen = late.wait_for(2);
    let trees = seen[1].2.as_ref().unwrap();
    assert_eq!(
        json(trees.old.as_deref().unwrap()),
        json("ports: {port: [{name: p1, ssh: {}}]}")
    );
}

#[test]
fn a_program_gets_no_tag_of_a_container_with_presence() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    let mut watch = hub.peer("watch");
    watch
        .register("running", "/ports", Registration::subscriber())
        .unwrap();
    ui.merge(
        "running",
        "/ports/port[name=p1]",
        "{ssh: {port: 22}}",
        false,
    )
    .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let yaml = loop {
        assert!(Instant::now() < end);
        let got = watch.poll(Duration::from_millis(20)).unwrap();
        let change = got.into_iter().find_map(|i| match i {
            Incoming::Change { yaml, .. } => yaml,
            _ => None,
        });
        if let Some(yaml) = change {
            break yaml;
        }
    };
    assert!(yaml.contains("22") && !yaml.contains('!'), "{yaml}");
    let kept = watch.read("running", "/ports").unwrap().yaml.unwrap();
    assert!(kept.contains("22") && !kept.contains('!'), "{kept}");
    // a program cannot write the tag
    let r = ui.merge(
        "running",
        "/ports/port[name=p2]",
        "ssh: !ydb!presence {}",
        false,
    );
    assert!(r.is_err(), "{r:?}");
}

#[test]
fn without_a_schema_a_mapping_without_members_is_in_the_trees() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let addr = format!("unix-abstract://ydb-apply-empty-{}-{n}", std::process::id());
    let hub = Hub::at(&addr, HubOptions::default());
    let mut ui = hub.peer("ui");
    ui.merge("main", "/", "{a: {other: 1}, q: {z: 1}}", false)
        .unwrap();
    let (apply, zero) = ([], Duration::ZERO);
    let ok = |_: &IncomingChange| Ok(());
    let owner = Owner::start_in(&addr, "o", "main", &["/a/b", "/q/r"], &apply, 0, zero, ok);
    // the change makes the mapping
    ui.merge("main", "/a/b", "{e: {}}", false).unwrap();
    ui.merge("main", "/a/b/c", "1", false).unwrap();
    // the last member of a mapping goes: the hub keeps the mapping
    ui.merge("main", "/a/b/e/f", "2", false).unwrap();
    ui.delete("main", "/a/b/e/f").unwrap();
    let seen = owner.wait_for(4);
    let tree = |n: usize, new: bool| {
        let trees = seen[n].2.as_ref().unwrap();
        let yaml = if new { &trees.new } else { &trees.old };
        yaml.as_deref().map(json)
    };
    // a mapping above the paths has no member of its own in the tree
    assert_eq!(tree(0, false), None);
    assert_eq!(tree(0, true), Some(json("a: {b: {e: {}}}")));
    assert_eq!(tree(1, false), Some(json("a: {b: {e: {}}}")));
    assert_eq!(tree(1, true), Some(json("a: {b: {e: {}, c: 1}}")));
    assert_eq!(tree(3, false), Some(json("a: {b: {e: {f: 2}, c: 1}}")));
    assert_eq!(tree(3, true), Some(json("a: {b: {e: {}, c: 1}}")));
    let now = ui.get("main", "/a/b").unwrap().yaml.unwrap();
    assert_eq!(json(&now), json("{e: {}, c: 1}"));
}

#[test]
fn without_a_schema_a_member_name_with_a_colon_is_whole_in_the_trees() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let addr = format!("unix-abstract://ydb-apply-colon-{}-{n}", std::process::id());
    let hub = Hub::at(&addr, HubOptions::default());
    let mut ui = hub.peer("ui");
    ui.merge("main", "/a", "{other: 1}", false).unwrap();
    let (apply, zero) = ([], Duration::ZERO);
    let ok = |_: &IncomingChange| Ok(());
    let owner = Owner::start_in(&addr, "o", "main", &["/a"], &apply, 0, zero, ok);
    // the change makes a mapping with a member that has `:` in its name
    ui.merge("main", "/a/b", "{\"x:y\": 1}", false).unwrap();
    ui.merge("main", "/a/b/c", "2", false).unwrap();
    let seen = owner.wait_for(2);
    let tree = |n: usize, new: bool| {
        let trees = seen[n].2.as_ref().unwrap();
        let yaml = if new { &trees.new } else { &trees.old };
        yaml.as_deref().map(json)
    };
    assert_eq!(tree(0, true), Some(json("a: {other: 1, b: {\"x:y\": 1}}")));
    assert_eq!(tree(1, false), Some(json("a: {other: 1, b: {\"x:y\": 1}}")));
}

#[test]
fn a_member_with_an_odd_name_is_in_the_trees_with_the_other_members() {
    for name in ["*", "**", "+", "a/b"] {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-apply-odd-{}-{n}", std::process::id());
        let hub = Hub::at(&addr, HubOptions::default());
        let mut ui = hub.peer("ui");
        let acl = |value: &str| format!("{{acl: {{'{name}': {value}, bob: 1, sub: {{x: 1}}}}}}");
        ui.merge("main", "/", &acl("1"), false).unwrap();
        let ok = |_: &IncomingChange| Ok(());
        let owner = Owner::start_in(&addr, "o", "main", &["/acl"], &[], 0, Duration::ZERO, ok);
        ui.merge("main", "/acl", &format!("'{name}': 2"), false)
            .unwrap();
        // the member goes, and it comes again
        let rest = "{bob: 1, sub: {x: 1}}";
        ui.edit("main", &[Edit::replace("/acl", rest)], false)
            .unwrap();
        ui.merge("main", "/", &acl("3"), false).unwrap();
        let without = format!("{{acl: {rest}}}");
        let want = [
            (acl("1"), acl("2")),
            (acl("2"), without.clone()),
            (without, acl("3")),
        ];
        for (got, (old, new)) in owner.wait_for(3).iter().zip(want) {
            let trees = got.2.as_ref().unwrap();
            assert_eq!(trees.old.as_deref().map(json), Some(json(&old)), "`{name}`");
            assert_eq!(trees.new.as_deref().map(json), Some(json(&new)), "`{name}`");
        }
    }
}

#[test]
fn a_node_that_changes_as_a_whole_is_whole_in_the_trees() {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let addr = format!("unix-abstract://ydb-apply-whole-{}-{n}", std::process::id());
    let hub = Hub::at(&addr, HubOptions::default());
    let mut ui = hub.peer("ui");
    let values = ["[1, 2]", "[1]", "{x: 1, y: 2}", "[3]", "5", "{x: 1}"];
    ui.merge("main", "/a", &format!("{{o: 1, b: {}}}", values[0]), false)
        .unwrap();
    let ok = |_: &IncomingChange| Ok(());
    let owner = Owner::start_in(&addr, "o", "main", &["/a"], &[], 0, Duration::ZERO, ok);
    for value in &values[1..] {
        ui.edit("main", &[Edit::replace("/a/b", value)], false)
            .unwrap();
    }
    let seen = owner.wait_for(values.len() - 1);
    for (got, pair) in seen.iter().zip(values.windows(2)) {
        let trees = got.2.as_ref().unwrap();
        let want = |b: &str| Some(json(&format!("a: {{o: 1, b: {b}}}")));
        assert_eq!(trees.old.as_deref().map(json), want(pair[0]), "{pair:?}");
        assert_eq!(trees.new.as_deref().map(json), want(pair[1]), "{pair:?}");
    }
}
