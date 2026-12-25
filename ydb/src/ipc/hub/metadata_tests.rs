//! `get` with `metadata: true` (docs/node-metadata-design.md).

use super::super::times::CLOCK;
use super::txn::{owner, sim, sim_with, APPLY};
use super::*;
use crate::ipc::message::NodeMetadata;
use crate::ipc::op::Nodes;

impl Sim {
    /// The answer to a `get` of `path`: its content and its metadata.
    fn read_with(
        &mut self,
        c: u64,
        (datastore, path, content): (&str, &str, Nodes),
        metadata: bool,
    ) -> (Option<Value>, Option<NodeMetadata>) {
        let op = Operation::Get {
            datastore: datastore.into(),
            path: path.into(),
            timeout_ms: None,
            content,
            metadata,
        };
        self.ask(c, Some(77), op);
        match self.take(c) {
            Message::Reply { reply, .. } => (reply.result.unwrap(), reply.metadata.map(|m| *m)),
            other => panic!("{other:?}"),
        }
    }

    /// The times at `path` and below it, each as `path=time`.
    fn times(&mut self, c: u64, datastore: &str, path: &str, content: Nodes) -> Vec<String> {
        let (_, metadata) = self.read_with(c, (datastore, path, content), true);
        let text = |ms: Option<u64>| ms.map_or("-".to_owned(), |ms| ms.to_string());
        let all = metadata.unwrap().modified.into_iter();
        all.map(|m| format!("{}={}", m.path, text(m.time_ms)))
            .collect()
    }

    /// The owners at `path` and below it, each as `path name [group] [lost]`.
    fn owners_at(&mut self, c: u64, datastore: &str, path: &str) -> Vec<String> {
        let (_, metadata) = self.read_with(c, (datastore, path, Nodes::All), true);
        let all = metadata.unwrap().owners.into_iter();
        all.map(|o| {
            let group = o.group.map(|g| format!(" {g}")).unwrap_or_default();
            let lost = if o.lost { " lost" } else { "" };
            format!("{} {}{group}{lost}", o.path, o.name)
        })
        .collect()
    }

    fn own(&mut self, name: &str, datastore: &str, path: &str, group: Option<&str>) -> u64 {
        let (c, _) = self.join(name);
        let mut op = owner(7, datastore, path, APPLY);
        if let Operation::Register { group: of, .. } = &mut op {
            *of = group.map(str::to_owned);
        }
        self.ask(c, Some(1), op);
        self.ack_owner(c, 1);
        c
    }
}

#[test]
fn a_get_with_metadata_gives_the_time_of_what_differs_from_the_node_above() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    CLOCK.set(Some(10));
    s.put(ui, 1, "running", "/ports/port[name=e0]", "{id: 1}");
    s.ack_ok(ui, 1);
    s.put(ui, 2, "running", "/ports/port[name=e1]", "{id: 2}");
    s.ack_ok(ui, 2);
    CLOCK.set(Some(20));
    s.put(ui, 3, "running", "/ports/port[name=e0]/id", "5");
    s.ack_ok(ui, 3);
    let all = s.times(ui, "running", "/", Nodes::All);
    assert_eq!(all, ["/d:ports=10", "/d:ports/port[name=e0]/id=20"]);
    let entry = s.times(ui, "running", "/ports/port[name=e1]", Nodes::All);
    assert_eq!(entry, ["/d:ports/port[name=e1]=10"]);
    let leaf = s.times(ui, "running", "/ports/port[name=e0]/id", Nodes::All);
    assert_eq!(leaf, ["/d:ports/port[name=e0]/id=20"]);
    // the data is the same as without it, and nothing is at this path
    let at = ("running", "/ports", Nodes::All);
    let (with, _) = s.read_with(ui, at, true);
    assert_eq!(s.read_with(ui, at, false), (with, None));
    assert!(s.times(ui, "running", "/clock", Nodes::All).is_empty());
}

#[test]
fn the_times_are_those_of_the_nodes_of_the_answer() {
    let mut s = sim_with(|cfg| {
        cfg.datastores.push(Datastore {
            name: "device".into(),
            content: "all".into(),
            ..cfg.datastores[0].clone()
        });
    });
    let (ui, _) = s.join("ui");
    let (c, _) = s.join("clockd");
    CLOCK.set(Some(10));
    s.put(ui, 1, "device", "/clock/zone", "utc");
    s.ack_ok(ui, 1);
    CLOCK.set(Some(20));
    s.ask(c, Some(1), owner(7, "device", "/clock", APPLY));
    s.ack_owner(c, 1);
    s.put(c, 2, "device", "/clock", "{zone: utc, ticks: 1}");
    s.ack_ok(c, 2);
    let config = s.times(ui, "device", "/clock", Nodes::Config);
    let state = s.times(ui, "device", "/clock", Nodes::State);
    let all = s.times(ui, "device", "/clock", Nodes::All);
    assert!(config.iter().all(|t| !t.contains("ticks")), "{config:?}");
    assert!(state.iter().all(|t| !t.contains("zone")), "{state:?}");
    assert!(all.contains(&"/d:clock/ticks=20".to_owned()), "{all:?}");
}

#[test]
fn a_node_without_a_time_below_one_with_a_time_has_an_entry_without_a_time() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    CLOCK.set(Some(0));
    s.put(ui, 1, "plain", "/a", "{x: 1, y: 1}");
    s.ack_ok(ui, 1);
    assert!(s.times(ui, "plain", "/a", Nodes::All).is_empty());
    CLOCK.set(Some(20));
    s.ask(
        ui,
        Some(2),
        edit("plain", vec![change(EditKind::Delete, "/a/x", None)], false),
    );
    s.ack_ok(ui, 2);
    assert_eq!(s.times(ui, "plain", "/a", Nodes::All), ["/a=20", "/a/y=-"]);
}

#[test]
fn a_get_with_metadata_names_the_owners_of_the_path_and_below_it() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    s.own("ifd", "running", "/ports/port[name=*]", None);
    let id = s.own("idd", "running", "/ports/port[name=e0]/id", None);
    s.own("other", "running", "/sys", None);
    let port = "/ports/port[name=*] ifd";
    let leaf = "/ports/port[name=e0]/id idd";
    assert_eq!(s.owners_at(ui, "running", "/ports"), [port, leaf]);
    let at = "/ports/port[name=e0]";
    assert_eq!(s.owners_at(ui, "running", at), [port, leaf]);
    // the most exact path only
    let at = "/ports/port[name=e0]/id";
    assert_eq!(s.owners_at(ui, "running", at), [leaf]);
    let at = "/ports/port[name=e1]/id";
    assert_eq!(s.owners_at(ui, "running", at), [port]);
    // no registration is there, or in this datastore
    assert!(s.owners_at(ui, "running", "/clock").is_empty());
    assert!(s.owners_at(ui, "plain", "/sys").is_empty());
    // a lost owner is still the owner
    s.closed_conn(id);
    let lost = format!("{leaf} lost");
    let at = "/ports/port[name=e0]/id";
    assert_eq!(s.owners_at(ui, "running", at), [lost]);
}

#[test]
fn an_owner_that_waits_or_ended_its_registration_is_not_in_the_answer() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let a = s.own("a", "running", "/sys", Some("sysd"));
    let (b, _) = s.join("b");
    let mut op = owner(7, "running", "/sys", APPLY);
    if let Operation::Register { group, .. } = &mut op {
        *group = Some("sysd".into());
    }
    s.ask(b, Some(1), op);
    s.take(b);
    s.own("mon", "running", "/sys", Some("mond"));
    let two = ["/sys a sysd", "/sys mon mond"];
    assert_eq!(s.owners_at(ui, "running", "/sys"), two);
    s.ask(a, Some(9), Operation::Unregister { reg: 7 });
    let left = s.owners_at(ui, "running", "/sys");
    assert!(!left.contains(&two[0].to_owned()), "{left:?}");
}

#[test]
fn the_metadata_goes_through_a_message() {
    use crate::ipc::message::{Modified, NodeOwner};
    let metadata = NodeMetadata {
        modified: vec![
            Modified {
                path: "/a".into(),
                time_ms: Some(5),
            },
            Modified {
                path: "/a/b".into(),
                time_ms: None,
            },
        ],
        owners: vec![NodeOwner {
            path: "/a".into(),
            name: "ifd".into(),
            group: Some("g".into()),
            lost: true,
        }],
    };
    for metadata in [Some(metadata), Some(NodeMetadata::default()), None] {
        let reply = Reply {
            id: 1,
            result: Ok(None),
            detail: None,
            stale: Vec::new(),
            version: None,
            unrefreshed: Vec::new(),
            metadata: metadata.map(Box::new),
        };
        let m = Message::Reply { to: None, reply };
        let text = m.to_bytes();
        let back =
            Message::from_text(std::str::from_utf8(&text).unwrap(), &Default::default()).unwrap();
        assert_eq!(back, m);
    }
    let bad = [
        "modified: 1\nowners: []",
        "modified: []\nowners: [{path: /a}]",
        "modified: [{path: /a, time: x}]\nowners: []",
        "modified: [{time: 1}]\nowners: []",
    ];
    for fields in bad {
        let text = format!("type: reply\nid: 1\nstatus: ok\n{fields}\n");
        let r = Message::from_text(&text, &Default::default());
        assert!(r.is_err(), "{fields}: {r:?}");
    }
}

#[test]
fn an_entry_of_a_sequence_has_the_time_of_the_sequence() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    CLOCK.set(Some(10));
    s.put(ui, 1, "running", "/extra/dns", "[a, b]");
    s.ack_ok(ui, 1);
    s.put(ui, 2, "plain", "/l", "[{x: 1}]");
    s.ack_ok(ui, 2);
    let dns = s.times(ui, "running", "/extra/dns[.=a]", Nodes::All);
    assert_eq!(dns.len(), 1, "{dns:?}");
    assert!(dns[0].ends_with("=10"), "{dns:?}");
    let below = s.times(ui, "plain", "/l/0/x", Nodes::All);
    assert_eq!(below.len(), 1, "{below:?}");
    assert!(below[0].ends_with("=10"), "{below:?}");
    // no such entry
    let none = s.times(ui, "running", "/extra/dns[.=c]", Nodes::All);
    assert!(none.is_empty(), "{none:?}");
}

#[test]
fn after_a_restart_a_group_has_one_lost_owner() {
    use super::txn::sim_saved;
    let dir = std::env::temp_dir().join(format!("ydb-metadata-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let join = |s: &mut Sim, name: &str| {
        let (c, _) = s.join(name);
        let mut op = owner(7, "running", "/sys", APPLY);
        if let Operation::Register { group, .. } = &mut op {
            *group = Some("sysd".into());
        }
        s.ask(c, Some(1), op);
        s.take(c);
        c
    };
    let lost = |takes_over: bool| {
        let mut s = sim_saved(|_| {}, Some(dir.clone()));
        let a = join(&mut s, "a");
        join(&mut s, "b");
        if takes_over {
            s.closed_conn(a);
        }
        drop(s);
        let mut s = sim_saved(|_| {}, Some(dir.clone()));
        let (ui, _) = s.join("ui");
        let owners = s.owners_at(ui, "running", "/sys");
        drop(s);
        std::fs::remove_dir_all(&dir).unwrap();
        owners
    };
    assert_eq!(lost(false), ["/sys a sysd lost"]);
    assert_eq!(lost(true), ["/sys b sysd lost"]);
}
