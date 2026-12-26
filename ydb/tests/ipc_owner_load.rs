//! An owner gives its data when the hub asks, through a real hub (docs/owner-load-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreSpec, Error, HubOptions, HubServer, Incoming, Peer, PeerOptions, Registration,
    SchemaSpec,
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

fn options() -> HubOptions {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-owner-load-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("pair.yang");
    std::fs::write(&file, MODULE).unwrap();
    HubOptions {
        schemas: vec![SchemaSpec {
            name: "sys".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores: vec![DatastoreSpec {
            schema: Some("sys".into()),
            ..DatastoreSpec::new("running")
        }],
        ..HubOptions::default()
    }
}

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn address() -> String {
        let n = N.fetch_add(1, Ordering::SeqCst);
        format!("unix-abstract://ydb-owner-load-{}-{n}", std::process::id())
    }

    fn at(addr: &str) -> Hub {
        let mut server = HubServer::new(options()).unwrap();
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

/// What the hub told about a load: the code of the error, and the warnings.
type Told = (Option<String>, Vec<ydb::ErrorEntry>);

/// A program that owns `/ports` of `running` in its own thread. It answers each load
/// with what `data` gives.
struct Owner {
    loads: Arc<AtomicUsize>,
    told: Arc<Mutex<Vec<Told>>>,
    /// The error of each load that the hub did not take.
    errors: Arc<Mutex<Vec<ydb::ErrorEntry>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// The answer to a load: the tree, or the code and the message of an error.
type Data = Result<Option<&'static str>, (&'static str, &'static str)>;

impl Owner {
    fn start(addr: &str, data: impl Fn() -> Data + Send + 'static) -> Owner {
        let loads = Arc::new(AtomicUsize::new(0));
        let told: Arc<Mutex<Vec<Told>>> = Arc::default();
        let stop = Arc::new(AtomicBool::new(false));
        let (ready, is_ready) = mpsc::channel();
        let addr = addr.to_owned();
        let errors: Arc<Mutex<Vec<ydb::ErrorEntry>>> = Arc::default();
        let errors2 = errors.clone();
        let (loads2, told2, stop2) = (loads.clone(), told.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            let options = PeerOptions {
                reconnect: true,
                ..PeerOptions::new("portd")
            };
            let mut p = Peer::connect(&addr, options).unwrap();
            let registration = Registration {
                handles: vec![],
                ..Registration::owner(0)
            };
            let reg = p.register("running", "/ports", registration).unwrap();
            ready.send(reg).unwrap();
            while !stop2.load(Ordering::SeqCst) {
                for i in p.poll(Duration::from_millis(10)).unwrap_or_default() {
                    match i {
                        Incoming::Get(get) => {
                            assert_eq!((get.reg, get.initial), (reg, true));
                            assert_eq!(get.paths, ["/ports"]);
                            loads2.fetch_add(1, Ordering::SeqCst);
                            let _ = match data() {
                                Ok(tree) => p.respond_get(&get, tree),
                                Err((code, message)) => p.respond_get_error(&get, code, message),
                            };
                        }
                        Incoming::LoadResult {
                            reg: of,
                            datastore,
                            error,
                            warnings,
                        } => {
                            assert_eq!((of, datastore.as_str()), (reg, "running"));
                            let code = error.as_ref().map(|e| e.code.clone());
                            told2.lock().unwrap().push((code, warnings));
                            errors2.lock().unwrap().extend(error);
                        }
                        Incoming::Apply(c) => {
                            let _ = p.respond(&c.request, None);
                        }
                        _ => {}
                    }
                }
            }
        });
        is_ready.recv_timeout(Duration::from_secs(10)).unwrap();
        Owner {
            loads,
            told,
            errors,
            stop,
            thread: Some(thread),
        }
    }

    /// Wait until the hub told the result of `n` loads.
    #[track_caller]
    fn told(&self, n: usize) -> Vec<Told> {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            let told = self.told.lock().unwrap().clone();
            if told.len() >= n {
                return told;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the hub told only {:?}", self.told.lock().unwrap());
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

fn mtu(p: &mut Peer) -> Option<String> {
    let got = p.get("running", "/ports/port[name=p1]/mtu").unwrap();
    got.yaml.map(|y| y.trim_end().to_owned())
}

fn code<T: std::fmt::Debug>(r: Result<T, Error>) -> String {
    match r {
        Err(Error::Remote { code, .. }) => code,
        other => panic!("no error of the hub: {other:?}"),
    }
}

const P1: &str = "ports: {port: [{name: p1, mtu: 1500}]}";

#[test]
fn an_owner_gives_its_data_and_the_hub_has_it() {
    let hub = Hub::at(&Hub::address());
    let owner = Owner::start(&hub.addr, || Ok(Some(P1)));
    assert_eq!(owner.told(1), [(None, vec![])]);
    assert_eq!(owner.loads.load(Ordering::SeqCst), 1);
    let mut ui = hub.peer("ui");
    assert_eq!(mtu(&mut ui).as_deref(), Some("1500"));
    // the summary of the peer has the handle
    let peers = ui.list_peers(Some("portd")).unwrap();
    assert_eq!(peers[0].registrations[0].handles, []);
    // the owner takes part in a change after its load
    ui.merge("running", "/ports/port[name=p1]/mtu", "9000", false)
        .unwrap();
    assert_eq!(mtu(&mut ui).as_deref(), Some("9000"));
}

#[test]
fn an_owner_without_data_answers_without_a_tree() {
    let hub = Hub::at(&Hub::address());
    let owner = Owner::start(&hub.addr, || Ok(None));
    assert_eq!(owner.told(1), [(None, vec![])]);
    let mut ui = hub.peer("ui");
    assert_eq!(mtu(&mut ui), None);
}

#[test]
fn data_that_the_schema_refuses_is_told_and_the_path_stays_closed() {
    let hub = Hub::at(&Hub::address());
    let bad = "ports: {port: [{name: p1, mtu: many}]}";
    let owner = Owner::start(&hub.addr, move || Ok(Some(bad)));
    let told = owner.told(1);
    assert_eq!(told[0].0.as_deref(), Some("invalid"));
    // the error has the fields of an error reply (docs/owner-edit-design.md)
    let error = owner.errors.lock().unwrap()[0].clone();
    assert_eq!(error.detail.layer, Some(ydb::Layer::Schema));
    assert_eq!(error.detail.error_tag.as_deref(), Some("invalid-value"));
    let path = error.detail.error_path.as_deref();
    assert_eq!(path, Some("/ports/port[name=p1]/mtu"));
    let mut ui = hub.peer("ui");
    let edit = ui.merge("running", "/ports/port[name=p1]/mtu", "9000", false);
    assert_eq!(code(edit), "owner_lost");
}

#[test]
fn an_error_of_the_owner_is_told() {
    let hub = Hub::at(&Hub::address());
    let owner = Owner::start(&hub.addr, || Err(("denied", "the disk is gone")));
    assert_eq!(owner.told(1)[0].0.as_deref(), Some("denied"));
}

#[test]
fn an_owner_gives_its_data_again_to_a_new_hub() {
    let addr = Hub::address();
    let hub = Hub::at(&addr);
    let owner = Owner::start(&addr, || Ok(Some(P1)));
    owner.told(1);
    drop(hub);
    let hub = Hub::at(&addr);
    assert_eq!(owner.told(2)[1], (None, vec![]));
    let mut ui = hub.peer("ui");
    assert_eq!(mtu(&mut ui).as_deref(), Some("1500"));
}
