//! An owner tells the hub a change of the configuration at its own paths, through a real
//! hub (docs/owner-edit-design.md).

mod support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ydb::{
    DatastoreSpec, Edit, Error, HubOptions, HubServer, Incoming, OwnerEdit, Peer, PeerOptions,
    Registration, Request, SchemaSpec,
};

static N: AtomicUsize = AtomicUsize::new(0);

const MODULE: &str = r#"
module push {
  namespace "urn:push";
  prefix p;
  container sys {
    leaf name { type string; }
    leaf mtu { type uint16; must ". > 67"; }
  }
}
"#;

fn options(owner_edit: OwnerEdit) -> HubOptions {
    let n = N.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-push-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("push.yang");
    std::fs::write(&file, MODULE).unwrap();
    HubOptions {
        schemas: vec![SchemaSpec {
            name: "sys".into(),
            files: vec![file],
            search: vec![],
        }],
        datastores: vec![
            DatastoreSpec {
                schema: Some("sys".into()),
                content: Some("config".into()),
                ..DatastoreSpec::new("running")
            },
            DatastoreSpec {
                schema: Some("sys".into()),
                content: Some("config".into()),
                commit_to: Some("running".into()),
                ..DatastoreSpec::new("candidate")
            },
        ],
        owner_edit,
        ..HubOptions::default()
    }
}

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start(owner_edit: OwnerEdit) -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-push-{}-{n}", std::process::id());
        let mut server = HubServer::new(options(owner_edit)).unwrap();
        server.listen(&addr).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let thread = std::thread::spawn(move || {
            while !s2.load(Ordering::SeqCst) {
                server.run_once(Some(Duration::from_millis(10))).unwrap();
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

    /// A peer that owns `/sys` of `running`.
    fn owner(&self, name: &str) -> Peer {
        let mut p = self.peer(name);
        support::own(&mut p, "running", "/sys", Registration::owner(0));
        p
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

fn value(p: &mut Peer, path: &str) -> Option<String> {
    let yaml = p.get("running", path).unwrap().yaml;
    yaml.map(|y| y.trim().to_owned())
}

#[test]
fn a_hub_without_the_setting_accepts_a_push_and_gives_the_warnings_of_the_full_check() {
    assert_eq!(HubOptions::default().owner_edit, OwnerEdit::Accept);
    let hub = Hub::start(OwnerEdit::Accept);
    let mut ui = hub.peer("ui");
    let mut a = hub.owner("a");
    // a correct value has no warning
    a.merge("running", "/sys/name", "r1", false).unwrap();
    assert!(a.warnings().is_empty());
    assert_eq!(value(&mut ui, "/sys/name").as_deref(), Some("r1"));
    // the value breaks a `must`: the hub takes it, and the reply has a warning
    a.merge("running", "/sys/mtu", "10", false).unwrap();
    let warnings = a.warnings().to_vec();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].code, "invalid");
    assert_eq!(warnings[0].detail.error_path.as_deref(), Some("/sys/mtu"));
    let tag = warnings[0].detail.error_app_tag.as_deref();
    assert_eq!(tag, Some("must-violation"));
    assert_eq!(value(&mut ui, "/sys/mtu").as_deref(), Some("10"));
    // the next request without a warning has none
    a.merge("running", "/sys/mtu", "1500", false).unwrap();
    assert!(a.warnings().is_empty());
    // a wrong type is an error, and the hub keeps its value
    let e = a.merge("running", "/sys/mtu", "many", false).unwrap_err();
    assert!(
        matches!(&e, Error::Remote { code, .. } if code == "invalid"),
        "{e}"
    );
    assert!(a.warnings().is_empty());
    assert_eq!(value(&mut ui, "/sys/mtu").as_deref(), Some("1500"));
}

#[test]
fn the_warnings_of_a_request_that_waited_stay_when_another_reply_is_dropped() {
    let hub = Hub::start(OwnerEdit::Accept);
    let mut a = hub.owner("a");
    // this request does not wait. Its reply comes while the next request waits.
    let edit = Edit::merge("/sys/name", "r1");
    let request = Request::Edit {
        datastore: "running".into(),
        edits: vec![edit],
        ignore: false,
        if_version: None,
        before: false,
        timeout: None,
    };
    let early = a.start(request).unwrap();
    a.merge("running", "/sys/mtu", "10", false).unwrap();
    assert_eq!(a.warnings().len(), 1);
    // the program drops the reply of the first request
    a.cancel(early).unwrap();
    assert_eq!(a.warnings().len(), 1, "{:?}", a.warnings());
}

#[test]
fn the_reply_of_a_request_that_does_not_wait_has_the_warnings() {
    let hub = Hub::start(OwnerEdit::Accept);
    let mut a = hub.owner("a");
    let id = a
        .start(Request::Edit {
            datastore: "running".into(),
            edits: vec![Edit::merge("/sys/mtu", "10")],
            ignore: false,
            if_version: None,
            before: false,
            timeout: None,
        })
        .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let warnings = 'reply: loop {
        assert!(Instant::now() < end, "no reply");
        for i in a.poll(Duration::from_millis(20)).unwrap() {
            if let Incoming::Reply {
                id: got,
                result,
                warnings,
            } = i
            {
                assert_eq!(got, id);
                assert!(result.is_ok(), "{result:?}");
                break 'reply warnings;
            }
        }
    };
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].code, "invalid");
}

#[test]
fn with_ask_the_hub_refuses_a_push_that_fails_the_full_check() {
    let hub = Hub::start(OwnerEdit::Ask);
    let mut ui = hub.peer("ui");
    let mut a = hub.owner("a");
    let e = a.merge("running", "/sys/mtu", "10", false).unwrap_err();
    assert!(
        matches!(&e, Error::Remote { code, .. } if code == "invalid"),
        "{e}"
    );
    assert_eq!(value(&mut ui, "/sys/mtu"), None);
    a.merge("running", "/sys/mtu", "1500", false).unwrap();
    assert!(a.warnings().is_empty());
    assert_eq!(value(&mut ui, "/sys/mtu").as_deref(), Some("1500"));
}

#[test]
fn the_lock_of_a_client_does_not_stop_a_push_and_stops_another_client() {
    for setting in [OwnerEdit::Accept, OwnerEdit::Ask] {
        let hub = Hub::start(setting);
        let mut ui = hub.peer("ui");
        let mut cli = hub.peer("cli");
        let mut a = hub.owner("a");
        ui.lock("running").unwrap();
        a.merge("running", "/sys/name", "r1", false).unwrap();
        assert_eq!(value(&mut ui, "/sys/name").as_deref(), Some("r1"));
        let e = cli.merge("running", "/sys/name", "r2", false).unwrap_err();
        assert!(
            matches!(&e, Error::Remote { code, .. } if code == "in_use"),
            "{e}"
        );
    }
}

#[test]
fn another_owner_of_the_path_gets_a_push_as_an_apply() {
    let hub = Hub::start(OwnerEdit::Accept);
    let mut a = hub.owner("a");
    let mut b = hub.owner("b");
    // the reply does not wait for the other owner
    a.merge("running", "/sys/name", "r1", false).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let change = 'fact: loop {
        assert!(Instant::now() < end, "no apply");
        for i in b.poll(Duration::from_millis(20)).unwrap() {
            if let Incoming::Apply(c) = i {
                b.respond(&c.request, None).unwrap();
                break 'fact c;
            }
        }
    };
    assert!(!change.back);
    assert_eq!(change.changes.len(), 1);
    assert_eq!(change.changes[0].path, "/push:sys/name");
    // the sender gets no request for its own change
    let own = a.poll(Duration::from_millis(100)).unwrap();
    assert!(own
        .iter()
        .all(|i| !matches!(i, Incoming::Apply(_) | Incoming::Check(_))));
}

#[test]
fn a_commit_tells_that_a_push_changed_its_target() {
    let hub = Hub::start(OwnerEdit::Accept);
    let mut ui = hub.peer("ui");
    let mut a = hub.owner("a");
    a.merge("running", "/sys/mtu", "9000", false).unwrap();
    // the client holds the lock and prepares a change
    ui.lock("running").unwrap();
    ui.merge("candidate", "/sys/name", "r1", false).unwrap();
    // the operator changes the device, and the program tells the hub
    a.merge("running", "/sys/mtu", "1500", false).unwrap();
    let e = ui.commit("candidate").unwrap_err();
    assert!(
        matches!(&e, Error::Remote { code, .. } if code == "version_mismatch"),
        "{e}"
    );
    assert_eq!(value(&mut ui, "/sys/mtu").as_deref(), Some("1500"));
    assert_eq!(value(&mut ui, "/sys/name"), None);
    // the client drops its changes, makes them again, and the commit succeeds
    ui.discard("candidate").unwrap();
    ui.merge("candidate", "/sys/name", "r1", false).unwrap();
    support::with_owner(&mut a, true, || ui.commit("candidate")).unwrap();
    assert_eq!(value(&mut ui, "/sys/name").as_deref(), Some("r1"));
    assert_eq!(value(&mut ui, "/sys/mtu").as_deref(), Some("1500"));
}
