//! `Peer::register` and `Peer::unregister` through a real hub (docs/register-design.md).

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// An owner registration of a program that can have copies: the peers of a test that own
/// one path are in one group.
fn copy(priority: i64) -> Registration {
    Registration {
        group: Some("copies".into()),
        ..Registration::owner(priority)
    }
}

use ydb::{
    Error, Handle, HubOptions, HubServer, Incoming, OnLost, OwnerState, Peer, PeerOptions,
    Registration,
};

static N: AtomicUsize = AtomicUsize::new(0);

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start() -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let addr = format!("unix-abstract://ydb-register-{}-{n}", std::process::id());
        let mut server = HubServer::new(HubOptions::default()).unwrap();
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
fn a_subscriber_gets_what_an_owner_writes() {
    let hub = Hub::start();
    let mut fan = hub.peer("fan");
    fan.register("main", "/fan", Registration::owner(0))
        .unwrap();
    fan.merge("main", "/fan", "speed: 1", false).unwrap();
    let mut ui = hub.peer("ui");
    let reg = ui
        .register("main", "/fan/**", Registration::subscriber())
        .unwrap();
    // the content of now, then `Synced`
    let mut first = Vec::new();
    while !first.contains(&Incoming::Synced { reg }) {
        first.extend(ui.poll(Duration::from_secs(5)).unwrap());
    }
    assert!(
        matches!(&first[..], [Incoming::Change { reg: r, .. }, Incoming::Synced { .. }] if *r == reg),
        "{first:?}"
    );
    fan.merge("main", "/fan", "speed: 2", false).unwrap();
    let next = wait_for(&mut ui, |i| matches!(i, Incoming::Change { .. }));
    assert!(
        matches!(next, Incoming::Change { reg: r, yaml: Some(y), .. } if r == reg && y.contains('2'))
    );
    // a peer that does not own the path cannot write it
    assert_eq!(
        code(ui.merge("main", "/fan", "speed: 3", false).unwrap_err()),
        "not_owner"
    );
}

#[test]
fn one_registration_owns_a_path_and_gets_its_changes() {
    let hub = Hub::start();
    let mut fan = hub.peer("fan");
    let both = Registration {
        subscriber: true,
        ..Registration::owner(0)
    };
    let reg = fan.register("main", "/fan", both.clone()).unwrap();
    fan.merge("main", "/fan", "speed: 1", false).unwrap();
    let change = wait_for(&mut fan, |i| matches!(i, Incoming::Change { .. }));
    assert!(matches!(change, Incoming::Change { reg: r, .. } if r == reg));
    // the data that the peer keeps: the options of a subscriber work with both roles
    let mut led = hub.peer("led");
    let local = Registration {
        local: true,
        ..both
    };
    led.register("main", "/led", local).unwrap();
    led.merge("main", "/led", "on: true", false).unwrap();
    assert_eq!(
        led.read("main", "/led/on").unwrap().yaml.as_deref(),
        Some("\"true\"\n")
    );
}

#[test]
fn unregister_ends_a_registration() {
    let hub = Hub::start();
    let mut fan = hub.peer("fan");
    let on_lost = Registration {
        on_lost: OnLost::Remove,
        ..Registration::owner(0)
    };
    let reg = fan.register("main", "/fan", on_lost).unwrap();
    fan.merge("main", "/fan", "speed: 1", false).unwrap();
    fan.unregister(reg).unwrap();
    // the state went as `on_lost` says, and the peer is not the owner
    assert_eq!(fan.get("main", "/fan").unwrap().yaml, None);
    assert_eq!(
        code(fan.event("main", "/fan", "speed: 2").unwrap_err()),
        "not_owner"
    );
    assert_eq!(code(fan.unregister(reg).unwrap_err()), "bad_value");
    // a subscription ends too
    let sub = fan
        .register("main", "/other/**", Registration::subscriber())
        .unwrap();
    fan.unregister(sub).unwrap();
    assert_eq!(code(fan.unregister(sub).unwrap_err()), "bad_value");
}

#[test]
fn a_registration_without_a_role_is_refused() {
    let hub = Hub::start();
    let mut fan = hub.peer("fan");
    let none = fan.register("main", "/fan", Registration::default());
    assert!(matches!(none, Err(Error::InvalidValue(_))), "{none:?}");
    // the hub refuses what a role cannot have
    let pattern = fan.register("main", "/fan/**", Registration::owner(0));
    assert_eq!(code(pattern.unwrap_err()), "bad_value");
    let mut handles = Registration::subscriber();
    handles.handles = vec![Handle::Call];
    assert_eq!(
        code(fan.register("main", "/fan", handles).unwrap_err()),
        "bad_value"
    );
    // only a subscriber keeps the data in the peer
    let local = Registration {
        local: true,
        ..Registration::owner(0)
    };
    let local = fan.register("main", "/fan", local);
    assert!(matches!(local, Err(Error::InvalidValue(_))), "{local:?}");
    // nothing stays of them
    fan.register("main", "/fan", Registration::owner(0))
        .unwrap();
}

#[test]
fn on_lost_has_three_names() {
    assert_eq!("remove".parse::<OnLost>().unwrap(), OnLost::Remove);
    assert_eq!("stale".parse::<OnLost>().unwrap(), OnLost::Stale);
    assert_eq!("keep".parse::<OnLost>().unwrap(), OnLost::Keep);
    let other = "forget".parse::<OnLost>();
    assert!(matches!(other, Err(Error::InvalidValue(_))), "{other:?}");
}

#[test]
fn a_call_reaches_only_an_owner_that_handles_calls() {
    let hub = Hub::start();
    let mut fan = hub.peer("fan");
    fan.register("main", "/quiet", Registration::owner(0))
        .unwrap();
    let calls = Registration {
        handles: vec![Handle::Call],
        ..Registration::owner(0)
    };
    let own = fan.register("main", "/fan", calls).unwrap();
    let mut ui = hub.peer("ui");
    let refused = ui.call("main", "/quiet/reset", None, Duration::from_secs(5));
    assert_eq!(code(refused.unwrap_err()), "no_owner");
    let id = ui
        .start(ydb::Request::Call {
            datastore: "main".into(),
            path: "/fan/reset".into(),
            yaml: None,
            timeout: Duration::from_secs(5),
        })
        .unwrap();
    let call = wait_for(&mut fan, |i| matches!(i, Incoming::Call(_)));
    let Incoming::Call(call) = call else {
        unreachable!()
    };
    // the call names the registration of the owner
    assert_eq!(call.reg, own);
    fan.respond(&call, Some("done: true")).unwrap();
    let reply = wait_for(&mut ui, |i| matches!(i, Incoming::Reply { .. }));
    assert!(matches!(reply, Incoming::Reply { id: i, result: Ok(_) } if i == id));
}

#[test]
fn the_second_owner_of_a_path_waits_and_then_is_the_first() {
    let hub = Hub::start();
    let mut a = hub.peer("a");
    let mut b = hub.peer("b");
    let first = a.register("main", "/svc", copy(10)).unwrap();
    let second = b.register("main", "/svc", copy(5)).unwrap();
    let told = wait_for(&mut b, |i| matches!(i, Incoming::Owner { .. }));
    assert!(matches!(
        told,
        Incoming::Owner { reg, state: OwnerState::Waiting, ref path, .. } if reg == second && path == "/svc"
    ));
    a.unregister(first).unwrap();
    let told = wait_for(&mut b, |i| matches!(i, Incoming::Owner { .. }));
    assert!(matches!(
        told,
        Incoming::Owner { reg, state: OwnerState::First, .. } if reg == second
    ));
}

#[test]
fn an_owner_that_handles_refresh_states_the_interval() {
    let hub = Hub::start();
    let mut stats = hub.peer("stats");
    let without = Registration {
        handles: vec![Handle::Refresh],
        ..Registration::owner(0)
    };
    assert_eq!(
        code(stats.register("main", "/stats", without).unwrap_err()),
        "bad_value"
    );
    let with = Registration {
        handles: vec![Handle::Refresh],
        refresh: Some(std::time::Duration::from_millis(200)),
        ..Registration::owner(0)
    };
    stats.register("main", "/stats", with).unwrap();
}

#[test]
fn an_owner_with_a_pattern_is_the_only_writer_of_the_nodes_that_it_matches() {
    let hub = Hub::start();
    let mut portd = hub.peer("portd");
    let mut ui = hub.peer("ui");
    let reg = portd
        .register("main", "/ports/*/oper", Registration::owner(0))
        .unwrap();
    portd.merge("main", "/ports/p1/oper", "up", false).unwrap();
    assert_eq!(
        code(
            ui.merge("main", "/ports/p1/oper", "down", false)
                .unwrap_err()
        ),
        "not_owner"
    );
    // a node that the pattern does not match is open
    ui.merge("main", "/ports/p1/mtu", "1500", false).unwrap();
    let now = ui.get("main", "/ports/p1/oper").unwrap().yaml;
    assert_eq!(now.as_deref(), Some("up\n"));
    // after the registration ends, the node has no owner
    portd.unregister(reg).unwrap();
    ui.merge("main", "/ports/p1/oper", "down", false).unwrap();
}
