//! The start of a datastore (docs/hub-config-design.md), and what a subscriber hears of the
//! loads of the owners (docs/storage-peer-design.md).

use super::super::times::CLOCK;
use super::load::LOAD;
use super::txn::{hub_with, owner, sim, sim_with};
use super::*;
use crate::ipc::hub::server::OwnerSpec;
use crate::ipc::message::Missing;

const TIMEOUT: u64 = 1500;

fn spec(group: &str, datastore: &str, paths: &[&str]) -> OwnerSpec {
    OwnerSpec {
        group: group.into(),
        datastore: datastore.into(),
        paths: paths.iter().map(|p| (*p).to_owned()).collect(),
    }
}

/// `sysd` has two paths of `running`, `ifd` has one, and `store` saves `running`.
fn waiting(cfg: &mut HubConfig) {
    cfg.owners = vec![
        spec("sysd", "running", &["/sys", "/clock"]),
        spec("ifd", "running", &["/ports"]),
    ];
    cfg.storage.insert("running".into(), "store".into());
    cfg.ready_timeout_ms = TIMEOUT;
}

/// `running` and `device`, which can have state. `own` owns `/if` and `/clock` of `device`.
fn device() -> (Sim, u64) {
    let mut s = sim_with(|c| {
        let mut device = c.datastores[0].clone();
        device.name = "device".into();
        device.content = "all".into();
        c.datastores.push(device);
    });
    let (own, _) = s.join("own");
    for (n, path) in [(1, "/if"), (2, "/clock")] {
        s.ask(own, Some(n), owner(n, "device", path, LOAD));
        s.ack_ok(own, n);
    }
    (s, own)
}

/// The registration of a storage peer.
fn saves(datastore: &str, config_only: bool) -> Operation {
    let mut op = watch(datastore, "/**", true, true, None);
    if let Operation::Register {
        loads,
        config_only: only,
        ..
    } = &mut op
    {
        *loads = true;
        *only = config_only;
    }
    op
}

fn gone(path: &str) -> Change {
    Change {
        kind: crate::ipc::op::EditKind::Remove,
        path: path.into(),
        payload: None,
    }
}

impl Sim {
    /// `name` registers `paths` of `running` as an owner with the group `group`, and gives
    /// `data`.
    fn comes(&mut self, name: &str, group: Option<&str>, paths: &[&str], data: &str) -> u64 {
        let (c, _) = self.join(name);
        self.gives_at(c, 7, group, paths, data);
        c
    }

    fn gives_at(&mut self, c: u64, reg: u64, group: Option<&str>, paths: &[&str], data: &str) {
        let mut op = owner(reg, "running", paths[0], LOAD);
        if let Operation::Register {
            group: g,
            more_paths,
            ..
        } = &mut op
        {
            *g = group.map(str::to_owned);
            *more_paths = paths[1..].iter().map(|p| (*p).to_owned()).collect();
        }
        self.manual_load = true;
        self.ask(c, Some(reg), op);
        self.manual_load = false;
        self.ack_ok(c, reg);
        let asked = self.load(c);
        self.answer_with(c, &asked.0, asked.1, data);
        match self.take(c) {
            Message::Notify {
                notice: Notice::Loaded { error: None, .. },
                ..
            } => {}
            other => panic!("{other:?}"),
        }
    }

    /// The notices for `c` until now, each as a text.
    fn heard(&mut self, c: u64) -> Vec<String> {
        let mut all = Vec::new();
        while self.inbox.get(&c).is_some_and(|q| !q.is_empty()) {
            let notice = match self.take(c) {
                Message::Notify { notice, .. } => notice,
                other => panic!("{other:?}"),
            };
            all.push(match notice {
                Notice::Change {
                    path,
                    delete,
                    payload,
                    cause,
                    ..
                } => {
                    let value = payload.map(|v| crate::ipc::wire::emit(&v.untagged()));
                    let value = value.unwrap_or_default().trim().replace('\n', " ");
                    let what = if delete { "-" } else { "+" };
                    format!("{what}{path} {value} {cause:?}")
                }
                Notice::Synced => "synced".into(),
                Notice::Stale { path, .. } => format!("stale {path}"),
                Notice::OwnerLoaded { paths, time_ms, .. } => {
                    format!("loaded {} {time_ms}", paths.join(" "))
                }
                Notice::Ready { missing, run, .. } => {
                    assert!(!run.is_empty());
                    let one = |m: &Missing| match &m.path {
                        Some(p) => format!(" {}{p}", m.name),
                        None => format!(" {}", m.name),
                    };
                    format!("ready{}", missing.iter().map(one).collect::<String>())
                }
                other => panic!("{other:?}"),
            });
        }
        all
    }

    /// The code of the answer to a merge by `c`.
    fn tries(&mut self, c: u64, id: u64, path: &str, value: &str) -> Option<Code> {
        self.put(c, id, "running", path, value);
        self.agree();
        match self.take(c) {
            Message::Reply { reply, .. } => reply.result.err().map(|e| e.0),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn the_start_is_complete_when_each_owner_gave_its_data_and_the_storage_peer_is_there() {
    CLOCK.set(Some(10));
    let mut s = sim_with(waiting);
    let (ui, _) = s.join("ui");
    // a path of the list is closed before its owner comes, and the other paths wait
    assert_eq!(s.tries(ui, 1, "/sys/mtu", "9000"), Some(Code::OwnerLost));
    assert_eq!(s.tries(ui, 2, "/extra/dns", "[a]"), Some(Code::NotReady));
    // another datastore does not wait
    s.put(ui, 3, "plain", "/a", "1");
    s.ack_ok(ui, 3);
    let (store, _) = s.join("store");
    s.ask(store, Some(4), saves("running", true));
    s.ack_ok(store, 4);
    assert_eq!(s.heard(store), ["+/ {} Request", "synced"]);
    // one of the two paths of `sysd`: the other one stays closed
    let sysd = s.comes("a", Some("sysd"), &["/sys"], "sys: {mtu: 1500}");
    assert_eq!(s.tries(ui, 5, "/clock/zone", "x"), Some(Code::OwnerLost));
    assert_eq!(s.tries(ui, 6, "/sys/mtu", "9000"), Some(Code::NotReady));
    // an owner writes its own data
    assert_eq!(s.tries(sysd, 7, "/sys/name", "r1"), None);
    assert_eq!(
        s.heard(store),
        [
            "+/d:sys mtu: 1500 Load",
            "loaded /sys 10",
            "+/d:sys/name r1 Request"
        ]
    );
    s.gives_at(sysd, 8, Some("sysd"), &["/clock"], "clock: {zone: utc}");
    assert_eq!(s.heard(store).last().unwrap(), "loaded /clock 10");
    // a peer without a group has its name for the list
    s.comes("ifd", None, &["/ports"], "ports: {port: [{name: e0}]}");
    let heard = s.heard(store);
    assert_eq!(heard[heard.len() - 2..], ["loaded /ports 10", "ready"]);
    assert_eq!(s.tries(ui, 9, "/extra/dns", "[a]"), None);
    assert_eq!(s.tries(ui, 10, "/sys/mtu", "9000"), None);
    // it is complete once: the loss of an owner changes nothing
    s.closed_conn(sysd);
    assert_eq!(s.tries(ui, 11, "/extra/dns", "[b]"), None);
    // a subscriber that comes later hears it at once
    let (late, _) = s.join("late");
    s.ask(late, Some(12), saves("running", true));
    s.ack_ok(late, 12);
    assert_eq!(s.heard(late).last().unwrap(), "ready");
}

#[test]
fn the_start_waits_for_the_storage_peer() {
    let mut s = sim_with(|c| {
        c.storage.insert("running".into(), "store".into());
        c.ready_timeout_ms = TIMEOUT;
    });
    let (ui, _) = s.join("ui");
    assert_eq!(s.tries(ui, 1, "/extra/dns", "[a]"), Some(Code::NotReady));
    // a subscriber without `loads`, and another peer, are not the storage peer
    let (store, _) = s.join("store");
    s.ask(store, Some(1), watch("running", "/**", true, true, None));
    s.ack_ok(store, 1);
    let (other, _) = s.join("other");
    s.ask(other, Some(1), saves("running", true));
    s.ack_ok(other, 1);
    assert_eq!(s.heard(other), ["+/ {} Request", "synced"]);
    assert_eq!(s.tries(ui, 2, "/extra/dns", "[a]"), Some(Code::NotReady));
    s.ask(store, Some(2), saves("running", true));
    assert_eq!(s.heard(other), ["ready"]);
    assert_eq!(s.tries(ui, 3, "/extra/dns", "[a]"), None);
}

#[test]
fn another_group_a_failed_load_and_a_peer_that_waits_are_not_the_owner() {
    let mut s = sim_with(|c| {
        c.owners = vec![spec("sysd", "running", &["/sys"])];
        c.ready_timeout_ms = TIMEOUT;
    });
    let (ui, _) = s.join("ui");
    s.comes("x", Some("other"), &["/sys"], "sys: {mtu: 1}");
    assert_eq!(s.tries(ui, 1, "/sys/mtu", "2"), Some(Code::OwnerLost));
    let mut op = owner(7, "running", "/sys", LOAD);
    if let Operation::Register { group, .. } = &mut op {
        *group = Some("sysd".into());
    }
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.manual_load = true;
    s.ask(a, Some(1), op.clone());
    s.ask(b, Some(1), op);
    s.manual_load = false;
    s.ack_ok(a, 1);
    let asked = s.load(a);
    s.answer_with(a, &asked.0, asked.1, "sys: {mtu: many}");
    assert!(s.loaded(a).0.is_some());
    assert_eq!(s.tries(ui, 2, "/extra/dns", "[a]"), Some(Code::NotReady));
    // the next peer of the group is the owner, and its load completes the start
    s.manual_load = true;
    s.closed_conn(a);
    s.manual_load = false;
    let asked = loop {
        if let Message::Request {
            id: Some(id),
            from,
            op: Operation::OwnerGet { .. },
        } = s.take(b)
        {
            break (from.unwrap(), id);
        }
    };
    s.answer_with(b, &asked.0, asked.1, "sys: {mtu: 3}");
    assert_eq!(s.tries(ui, 3, "/extra/dns", "[a]"), None);
}

#[test]
fn a_registration_above_the_path_of_the_list_opens_it() {
    let mut s = sim_with(|c| {
        c.owners = vec![spec("ifd", "running", &["/ports/port[name=*]"])];
        c.ready_timeout_ms = TIMEOUT;
    });
    let (ui, _) = s.join("ui");
    // no data at the path of the list
    s.comes("i", Some("ifd"), &["/ports"], "{}");
    assert_eq!(s.tries(ui, 1, "/ports/port[name=e0]/id", "1"), None);
}

#[test]
fn the_start_ends_with_the_time() {
    let mut s = sim_with(waiting);
    let (ui, _) = s.join("ui");
    s.comes("ifd", Some("ifd"), &["/ports"], "{}");
    let (watcher, _) = s.join("watcher");
    s.ask(watcher, Some(1), saves("running", false));
    s.ack_ok(watcher, 1);
    s.advance(1);
    s.advance(TIMEOUT - 1);
    assert_eq!(s.tries(ui, 1, "/extra/dns", "[a]"), Some(Code::NotReady));
    s.advance(1);
    let heard = s.heard(watcher);
    assert_eq!(heard.last().unwrap(), "ready sysd/sys sysd/clock store");
    assert_eq!(s.tries(ui, 2, "/extra/dns", "[a]"), None);
    // the path of an owner that did not come stays closed until it comes
    assert_eq!(s.tries(ui, 3, "/sys/mtu", "9000"), Some(Code::OwnerLost));
    s.comes("sysd", None, &["/sys", "/clock"], "sys: {mtu: 1500}");
    assert_eq!(s.tries(ui, 4, "/sys/mtu", "9000"), None);
}

#[test]
fn a_commit_waits_for_the_start_too() {
    let mut s = sim_with(|c| {
        c.storage.insert("running".into(), "store".into());
    });
    let (ui, _) = s.join("ui");
    s.put(ui, 1, "candidate", "/extra/dns", "[a]");
    s.ack_ok(ui, 1);
    let commit = Operation::Commit {
        datastore: "candidate".into(),
        timeout_ms: None,
    };
    s.ask(ui, Some(2), commit.clone());
    assert_eq!(s.ack_err(ui, 2), Code::NotReady);
    let (store, _) = s.join("store");
    s.ask(store, Some(1), saves("running", true));
    s.ask(ui, Some(3), commit);
    s.ack_ok(ui, 3);
}

#[test]
fn a_datastore_without_a_list_is_ready_and_a_bad_list_stops_the_hub() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    assert_eq!(s.tries(ui, 1, "/extra/dns", "[a]"), None);
    let (w, _) = s.join("w");
    s.ask(w, Some(1), saves("plain", false));
    s.ack_ok(w, 1);
    assert_eq!(s.heard(w), ["synced", "ready"]);
    for bad in [
        spec("a", "none", &["/sys"]),
        spec("a", "running", &["/none"]),
        spec("a", "running", &["sys["]),
        spec("a", "running", &[]),
        spec("", "running", &["/sys"]),
    ] {
        let of = |c: &mut HubConfig| c.owners = vec![bad.clone()];
        assert!(hub_with(of).is_err(), "{bad:?}");
    }
    for (datastore, name) in [("none", "store"), ("running", "")] {
        let of = |c: &mut HubConfig| {
            c.storage.insert(datastore.into(), name.into());
        };
        assert!(hub_with(of).is_err());
    }
}

#[test]
fn a_subscriber_of_the_configuration_gets_no_state() {
    let (mut s, own) = device();
    CLOCK.set(Some(10));
    s.put(own, 3, "device", "/if/port", "[{name: p0, mtu: 1, rx: 1}]");
    s.ack_ok(own, 3);
    let (c, _) = s.join("c");
    s.ask(c, Some(1), saves("device", true));
    s.ack_ok(c, 1);
    let heard = s.heard(c);
    assert!(
        heard[0].contains("mtu: 1") && !heard[0].contains("rx"),
        "{heard:?}"
    );
    let mut writes = 3;
    let mut write = |s: &mut Sim, path: &str, value: &str| {
        writes += 1;
        CLOCK.set(Some(10 * writes));
        s.put(own, writes, "device", path, value);
        s.ack_ok(own, writes);
        s.heard(c)
    };
    // a new value of state is no change of the configuration
    assert!(write(&mut s, "/if/port[name=p0]/rx", "2").is_empty());
    assert!(write(&mut s, "/if/port", "[{name: p0, rx: 3}]").is_empty());
    assert!(write(&mut s, "/clock/ticks", "1").is_empty());
    // configuration and state together
    let both = write(&mut s, "/clock", "{zone: utc, ticks: 5}");
    assert_eq!(both, ["+/d:clock zone: utc Request"]);
    // state makes an entry: its key is configuration (RFC 7950 §7.8.2)
    let list = write(&mut s, "/if/port", "[{name: p0, rx: 4}, {name: p1, rx: 1}]");
    assert_eq!(list, ["+/d:if/port - name: p1 Request"]);
    let deep = write(&mut s, "/if/eth[name=e9]/stats/rx", "1");
    assert_eq!(deep, ["+/d:if/eth - name: e9 Request"]);
    s.ask(
        own,
        Some(90),
        edit(
            "device",
            vec![gone("/clock/ticks"), gone("/clock/zone")],
            false,
        ),
    );
    s.ack_ok(own, 90);
    assert_eq!(s.heard(c), ["-/d:clock/zone  Request"]);
}

#[test]
fn a_subscriber_of_the_configuration_gets_each_name_in_one_form() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    s.put(ui, 1, "running", "/sys/mtu", "9000");
    s.ack_ok(ui, 1);
    let (c, _) = s.join("c");
    s.ask(c, Some(1), saves("running", true));
    s.ack_ok(c, 1);
    // the path of a change has the module (`/d:sys`), so the first content has it too
    assert_eq!(
        s.heard(c),
        ["+/ d:sys:   mtu: 9000 Request", "synced", "ready"]
    );
    s.put(ui, 2, "running", "/", "sys: {mtu: 1500}");
    s.ack_ok(ui, 2);
    let heard = s.heard(c);
    assert!(heard.iter().all(|h| h.contains("d:sys")), "{heard:?}");
}

#[test]
fn a_subscriber_without_loads_gets_what_it_got_before() {
    let mut s = sim();
    let (c, _) = s.join("c");
    s.ask(c, Some(1), watch("running", "/**", true, true, None));
    s.ack_ok(c, 1);
    s.comes("sysd", None, &["/sys"], "sys: {mtu: 1}");
    assert_eq!(s.heard(c), ["synced", "+/d:sys mtu: 1 Request"]);
    // the two fields are for a subscriber
    for (loads, config_only) in [(true, false), (false, true)] {
        let mut op = owner(9, "running", "/clock", LOAD);
        if let Operation::Register {
            loads: l,
            config_only: o,
            ..
        } = &mut op
        {
            (*l, *o) = (loads, config_only);
        }
        s.ask(c, Some(9), op);
        assert_eq!(s.ack_err(c, 9), Code::BadValue);
    }
}

#[test]
fn the_data_that_goes_with_its_owner_has_the_cause_lost() {
    let mut s = sim();
    let (c, _) = s.join("c");
    s.ask(c, Some(1), saves("plain", true));
    s.ack_ok(c, 1);
    let (own, _) = s.join("own");
    let mut op = owner(7, "plain", "/a", LOAD);
    if let Operation::Register { on_lost, .. } = &mut op {
        *on_lost = vec![crate::ipc::op::LostMark::Remove];
    }
    s.ask(own, Some(1), op);
    s.ack_ok(own, 1);
    s.put(own, 2, "plain", "/a", "{x: 1}");
    s.ack_ok(own, 2);
    s.heard(c);
    s.closed_conn(own);
    assert_eq!(s.heard(c), ["-/a  Lost"]);
}

fn change(kind: crate::ipc::op::EditKind, path: &str, yaml: &str) -> Change {
    let limits = crate::ipc::wire::Limits::default().with_tags();
    Change {
        kind,
        path: path.into(),
        payload: Some(crate::ipc::wire::parse(yaml, &limits).unwrap()),
    }
}

#[test]
fn an_entry_that_state_replaces_is_still_configuration() {
    use crate::ipc::op::EditKind::Replace;
    let (mut s, own) = device();
    CLOCK.set(Some(10));
    s.put(own, 3, "device", "/if/port", "[{name: p0, mtu: 1, rx: 1}]");
    s.ack_ok(own, 3);
    let (c, _) = s.join("c");
    s.ask(c, Some(1), saves("device", true));
    s.ack_ok(c, 1);
    s.heard(c);
    // the entry keeps its time, but the subscriber hears that it went
    CLOCK.set(Some(20));
    let new = change(Replace, "/if/port[name=p0]", "{name: p0, rx: 5}");
    s.ask(own, Some(4), edit("device", vec![new], false));
    s.ack_ok(own, 4);
    let last = s.heard(c).pop();
    assert_eq!(
        last.as_deref(),
        Some("+/d:if/port[name=p0] name: p0 Request")
    );
    CLOCK.set(Some(30));
    let new = change(Replace, "/if/port", "[{name: p0, rx: 6}]");
    s.ask(own, Some(5), edit("device", vec![new], false));
    s.ack_ok(own, 5);
    let last = s.heard(c).pop();
    assert_eq!(last.as_deref(), Some("+/d:if/port - name: p0 Request"));
}

#[test]
fn a_subscriber_of_the_configuration_gets_the_order_of_a_list() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let (c, _) = s.join("c");
    s.ask(c, Some(1), saves("running", true));
    s.ack_ok(c, 1);
    s.heard(c);
    // the tag of the list tells that a user orders it, so the value starts at the list
    s.put(ui, 2, "running", "/if/eth[name=b]/mtu", "1");
    s.ack_ok(ui, 2);
    match s.take(c) {
        Message::Notify {
            notice:
                Notice::Change {
                    path,
                    payload: Some(v),
                    ..
                },
            ..
        } => {
            assert_eq!(path, "/d:if/eth");
            let text = crate::ipc::wire::emit(&v);
            assert!(text.contains("!ydb!user-list:name"), "{text}");
            assert!(
                text.contains("name: b") && text.contains("mtu: 1"),
                "{text}"
            );
        }
        other => panic!("{other:?}"),
    }
    // the hub orders this one
    s.put(ui, 3, "running", "/if/port[name=b]/mtu", "1");
    s.ack_ok(ui, 3);
    assert_eq!(s.heard(c), ["+/d:if/port[name=b]/mtu 1 Request"]);
}

#[test]
fn each_form_of_a_path_in_an_ordered_list_gives_the_same_entry() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let (c, _) = s.join("c");
    s.ask(c, Some(1), saves("running", true));
    s.ack_ok(c, 1);
    s.heard(c);
    let mut id = 1;
    let mut write = |path: &str, value: &str| {
        id += 1;
        s.put(ui, id, "running", path, value);
        s.ack_ok(ui, id);
        s.heard(c)
    };
    // the key can be a plain step
    assert_eq!(
        write("/if/eth/e0/mtu", "7"),
        ["+/d:if/eth - name: e0   mtu: 7 Request"]
    );
    // an entry without a value has its key from the path
    assert_eq!(
        write("/if/eth[name=e1]", "''"),
        ["+/d:if/eth - name: e1 Request"]
    );
    assert_eq!(
        write("/extra/hop[.=v]", "''"),
        ["+/d:extra/hop - v Request"]
    );
    // a position replaces a value: the whole leaf-list comes, and its tag tells the order
    write("/extra/hop", "[x]");
    let whole = |value: &str| {
        let new = format!("+/d:extra/hop {value} Request");
        ["-/d:extra/hop  Request".to_owned(), new]
    };
    assert_eq!(write("/extra/hop[1]", "w"), whole("- v - w"));
    assert_eq!(write("/extra/hop/0", "u"), whole("- u - w"));
    // a write at a value makes another value of it
    assert_eq!(write("/extra/hop[.=u]", "o"), whole("- o - w"));
    // also below an entry of another list
    let new = "+/d:if/eth - name: e9   via:     - q Request";
    assert_eq!(
        write("/if/eth[name=e9]/via[0]", "q"),
        ["-/d:if/eth[name=e9]/via  Request", new]
    );
}

#[test]
fn a_subscriber_of_the_configuration_gets_no_position() {
    use crate::ipc::op::EditKind::Merge;
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let (c, _) = s.join("c");
    for (id, datastore) in [(1, "running"), (2, "plain")] {
        s.ask(c, Some(id), saves(datastore, true));
        s.ack_ok(c, id);
        s.heard(c);
    }
    let mut id = 1;
    let mut edits = |datastore: &str, list: Vec<Change>| {
        id += 1;
        s.ask(ui, Some(id), edit(datastore, list, false));
        s.ack_ok(ui, id);
        s.heard(c)
    };
    // the list comes one time, as it is after the edit
    edits("running", vec![change(Merge, "/extra/hop", "[a, b, c]")]);
    let two = vec![change(Merge, "/extra/hop[0]", "x"), gone("/extra/hop[1]")];
    assert_eq!(
        edits("running", two),
        ["-/d:extra/hop  Request", "+/d:extra/hop - x - c Request"]
    );
    // the hub can have a value two times, and a removal takes one of them
    edits("running", vec![change(Merge, "/extra/hop[1]", "x")]);
    assert_eq!(
        edits("running", vec![gone("/extra/hop[0]")]),
        ["-/d:extra/hop  Request", "+/d:extra/hop - x Request"]
    );
    edits("plain", vec![change(Merge, "/a", "[x, y]")]);
    assert_eq!(
        edits("plain", vec![gone("/a[-1]")]),
        ["-/a  Request", "+/a - x Request"]
    );
    // a removal of a value by its name stays
    let named = gone("/extra/hop[.=x]");
    assert_eq!(
        edits("running", vec![named]),
        ["-/d:extra/hop[.=x]  Request"]
    );
    // but not if the hub has another one, or if the write makes another value of it
    edits("running", vec![change(Merge, "/extra/hop", "[x, y]")]);
    edits("running", vec![change(Merge, "/extra/hop[1]", "x")]);
    assert_eq!(
        edits("running", vec![change(Merge, "/extra/hop[.=x]", "z")]),
        ["-/d:extra/hop  Request", "+/d:extra/hop - z - x Request"]
    );
    edits("running", vec![change(Merge, "/extra/hop[0]", "x")]);
    assert_eq!(
        edits("running", vec![gone("/extra/hop[.=x]")]),
        ["-/d:extra/hop  Request", "+/d:extra/hop - x Request"]
    );
    // a number is the name of a member in a mapping
    edits("plain", vec![change(Merge, "/m", "{0: a, 1: b}")]);
    assert_eq!(
        edits("plain", vec![change(Merge, "/m[0]", "c")]),
        ["+/m[0] c Request"]
    );
    assert_eq!(edits("plain", vec![gone("/m[0]")]), ["-/m[0]  Request"]);
}

#[test]
fn a_list_that_comes_again_keeps_its_tags_and_its_stale_marks() {
    use crate::ipc::op::EditKind::Merge;
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let (c, _) = s.join("c");
    let write = |s: &mut Sim, id: u64, path: &str, yaml: &str| {
        s.ask(
            ui,
            Some(id),
            edit("plain", vec![change(Merge, path, yaml)], false),
        );
        s.ack_ok(ui, id);
    };
    write(
        &mut s,
        1,
        "/t",
        "%TAG !ydb! tag:github.com/neoul/ydb-rs/\n---\n[{l: !ydb!list:k [{k: 1, v: 1}]}]",
    );
    s.ask(c, Some(1), saves("plain", true));
    s.ack_ok(c, 1);
    s.heard(c);
    write(&mut s, 2, "/t[0]/l[k=1]/v", "2");
    let raw = format!("{:?}", s.take(c));
    let raw = raw + &format!("{:?}", s.take(c));
    assert!(raw.contains("!ydb!list:k"), "{raw}");
    // the hub still has the mark of the list
    write(&mut s, 3, "/s", "[1, 2]");
    let store = s.hub.stores.get_mut("plain").unwrap();
    store.mark_stale(&["s".to_owned()]);
    s.heard(c);
    write(&mut s, 4, "/s[0]", "5");
    assert_eq!(
        s.heard(c),
        ["-/s  Request", "+/s - 5 - 2 Request", "stale /s"]
    );
    // a write of all of the list makes it current
    write(&mut s, 5, "/s", "[3]");
    assert_eq!(s.heard(c), ["+/s - 3 Request"]);
}

#[test]
fn a_subscriber_with_loads_knows_where_a_change_ends() {
    use crate::ipc::op::EditKind::{Merge, Replace};
    let (mut s, own) = device();
    s.put(own, 3, "device", "/clock", "{zone: utc, ticks: 1}");
    s.ack_ok(own, 3);
    let (c, _) = s.join("c");
    s.ask(c, Some(1), saves("device", true));
    let (w, _) = s.join("w");
    s.ask(w, Some(1), watch("device", "/**", true, true, None));
    for id in [c, w] {
        s.ack_ok(id, 1);
        s.heard(id);
    }
    // the last change is of state, and `c` does not get it
    let edits = vec![
        change(Replace, "/clock/zone", "cet"),
        change(Merge, "/if/port[name=p1]/mtu", "9"),
        change(Merge, "/clock/ticks", "2"),
    ];
    s.ask(own, Some(4), edit("device", edits, false));
    s.ack_ok(own, 4);
    let mut more = |id: u64| {
        let mut all = Vec::new();
        while s.inbox.get(&id).is_some_and(|q| !q.is_empty()) {
            match s.take(id) {
                Message::Notify {
                    notice: Notice::Change { more, .. },
                    ..
                } => all.push(more),
                other => panic!("{other:?}"),
            }
        }
        all
    };
    assert_eq!(more(c), [true, true, false]);
    // another subscriber gets `more` for the parts of one value only
    assert_eq!(more(w), [false; 4]);
}

#[test]
fn a_path_of_the_list_stays_closed_without_a_load() {
    let mut s = sim_with(waiting);
    let (ui, _) = s.join("ui");
    let (c, _) = s.join("ifd");
    let mut op = owner(7, "running", "/ports", LOAD);
    if let Operation::Register { group, .. } = &mut op {
        *group = Some("ifd".into());
    }
    s.manual_load = true;
    s.ask(c, Some(7), op);
    s.manual_load = false;
    s.ack_ok(c, 7);
    // another registration of the same peer has another path
    let mut other = owner(9, "running", "/if", LOAD);
    if let Operation::Register { group, .. } = &mut other {
        *group = Some("ifd".into());
    }
    s.ask(c, Some(9), other);
    s.ask(c, Some(8), Operation::Unregister { reg: 7 });
    s.advance(1);
    s.advance(TIMEOUT);
    let write = |s: &mut Sim, id| s.tries(ui, id, "/ports/port[name=a]/id", "1");
    assert_eq!(write(&mut s, 2), Some(Code::OwnerLost));
    s.ask(c, Some(10), Operation::Unregister { reg: 9 });
    // after a load, the owner can end
    let c = s.comes("ifd2", Some("ifd"), &["/ports"], "{}");
    s.ask(c, Some(8), Operation::Unregister { reg: 7 });
    s.ack_ok(c, 8);
    assert_eq!(write(&mut s, 3), None);
}
