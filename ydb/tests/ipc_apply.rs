//! The owners of a path examine and apply a change, through a real hub
//! (docs/transaction-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreSpec, DeltaOp, Edit, EditOptions, Error, Handle, HubOptions, HubServer, Incoming,
    IncomingChange, Peer, PeerOptions, Registration, SchemaSpec,
};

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

/// What an owner got: `check` or `apply`, and the request.
type Seen = Arc<Mutex<Vec<(&'static str, IncomingChange)>>>;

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
            ready.send(reg).unwrap();
            while !stop2.load(Ordering::SeqCst) {
                for i in p.poll(Duration::from_millis(10)).unwrap_or_default() {
                    let (kind, change) = match i {
                        Incoming::Check(c) => ("check", c),
                        Incoming::Apply(c) => ("apply", c),
                        _ => continue,
                    };
                    seen2.lock().unwrap().push((kind, change.clone()));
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
        Owner::start(addr, name, &[Handle::Apply], 0, Duration::ZERO, |_| Ok(()))
    }

    /// What the owner got until now.
    fn seen(&self) -> Vec<(&'static str, IncomingChange)> {
        self.seen.lock().unwrap().clone()
    }

    /// Wait until the owner got `n` requests.
    #[track_caller]
    fn wait_for(&self, n: usize) -> Vec<(&'static str, IncomingChange)> {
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

const P1_MTU: &str = "/pair:ports/port[name=p1]/mtu";

#[test]
fn an_owner_gets_the_old_and_the_new_content_and_the_list_of_differences() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    ui.merge("running", "/ports/port[name=p1]", "mtu: 1500", false)
        .unwrap();
    let slow = Duration::from_millis(150);
    let owner = Owner::start(&hub.addr, "fwd", &[Handle::Apply], 0, slow, |_| Ok(()));
    let start = Instant::now();
    ui.merge("running", "/ports/port[name=p1]/mtu", "9000", false)
        .unwrap();
    assert!(start.elapsed() >= slow, "the edit did not wait");
    let seen = owner.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let (kind, change) = &seen[0];
    assert_eq!(*kind, "apply");
    // all of the content at the path of the registration, before and after
    let content = |yaml: &str| ydb::Node::from_yaml(yaml).unwrap().to_json();
    let (old, new) = (
        change.contents[0].old.as_deref().unwrap(),
        change.contents[0].new.as_deref().unwrap(),
    );
    assert!(!old.contains('!') && !new.contains('!'), "{old}{new}");
    assert_eq!(content(old), content("port: [{mtu: 1500, name: p1}]"));
    assert_eq!(content(new), content("port: [{mtu: 9000, name: p1}]"));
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
    let owner = Owner::start(
        &hub.addr,
        "fwd",
        &[Handle::Apply],
        0,
        Duration::ZERO,
        refuse,
    );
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
    let apply = [Handle::Apply];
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
    let (was, now) = (&first.contents[0], &back.contents[0]);
    assert_eq!((&now.old, &now.new), (&was.new, &was.old), "{seen:?}");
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
    // the differences of the two contents the other way: the entry that deletes first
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
fn a_checker_refuses_and_no_applier_is_asked() {
    let hub = Hub::start();
    let mut ui = hub.peer("ui");
    let refuse = |c: &IncomingChange| match entries(c)[0].3.as_deref() {
        Some("9999") => Err(("invalid", "too large")),
        _ => Ok(()),
    };
    let (check, apply) = ([Handle::Check], [Handle::Apply]);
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
    assert_eq!(judge.seen().len(), 2);
    assert_eq!(fwd.seen().len(), 1, "the applier was asked");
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
    let _owner = Owner::start(&addr, "fwd", &[Handle::Apply], 0, slow, |_| Ok(()));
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
    let owner = Owner::start(&hub.addr, "fwd", &[Handle::Apply], 0, slow, |_| Ok(()));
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
    assert_eq!(
        seen[1].1.contents[0].new, seen[0].1.contents[0].old,
        "{seen:?}"
    );
    assert_eq!(seen[0].1.contents[0].old, None, "{seen:?}");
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
    let handles = [Handle::Check, Handle::Apply];
    let answer = |c: &IncomingChange| match &c.contents[0].new {
        Some(new) if new.contains("bad") => Err(("invalid", "no")),
        _ => Ok(()),
    };
    let zero = Duration::ZERO;
    let owner = Owner::start_in(&addr, "sysd", "main", &["/sys"], &handles, 0, zero, answer);
    ui.merge("main", "/sys/note", "good", false).unwrap();
    let seen = owner.wait_for(2);
    assert_eq!((seen[0].0, seen[1].0), ("check", "apply"));
    let content = &seen[1].1.contents[0];
    assert_eq!(content.path, "/sys");
    assert_eq!(content.old.as_deref(), Some("mtu: 1500\n"));
    assert_eq!(content.new.as_deref(), Some("mtu: 1500\nnote: good\n"));
    // the owner refuses the change: the datastore keeps its content
    let r = ui.merge("main", "/sys/note", "bad", false);
    assert_eq!(code(r), "invalid");
    let now = ui.get("main", "/sys/note").unwrap();
    assert_eq!(now.yaml.as_deref(), Some("good\n"));
}
