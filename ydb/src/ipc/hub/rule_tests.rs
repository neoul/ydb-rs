//! Who writes a node: the registrations and the kind of the node decide
//! (docs/write-rule-design.md).

use super::*;
use crate::ipc::op::{Handle, LostMark, Role as RegRole};

const MODULE: &str = "module w { yang-version 1.1; namespace urn:w; prefix w;
  container ifs {
    list if {
      key name;
      leaf name { type string; }
      leaf mtu { type uint16; }
      leaf oper { config false; type string; }
    }
  }
  container stats { config false; leaf up { type uint32; } }
}";

fn datastore(name: &str, schema: Option<&str>) -> Datastore {
    Datastore {
        name: name.into(),
        // the hub does not read it
        schema: schema.map(str::to_owned),
        content: "all".into(),
        config_from: None,
        message_defaults: "keep".into(),
        commit_to: None,
    }
}

/// A hub with `main` (with a schema that has configuration and state) and `plain` (without
/// a schema).
fn sim() -> Sim {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-hub-rule-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("w.yang"), MODULE).unwrap();
    let mut set = crate::schema::SchemaSet::new();
    set.load_file(dir.join("w.yang")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut schemas = schemas::Schemas::default();
    schemas.sets.insert("w".into(), std::sync::Arc::new(set));
    let cfg = HubConfig {
        datastores: vec![datastore("main", Some("w")), datastore("plain", None)],
        ..HubConfig::default()
    };
    let mut s = Sim::with(HubConfig::default());
    s.hub = Hub::with_schemas(cfg, &schemas).unwrap();
    s
}

fn owner(reg: u64, datastore: &str, path: &str, handles: &[Handle]) -> Operation {
    Operation::Register {
        reg,
        datastore: datastore.into(),
        path: path.into(),
        more_paths: Vec::new(),
        roles: vec![RegRole::Owner],
        handles: handles.to_vec(),
        priority: 0,
        on_lost: vec![],
        refresh_ms: None,
        group: None,
        initial: true,
        tags: true,
        schema: None,
        loads: false,
        config_only: false,
    }
}

impl Sim {
    /// The peer `name`, which owns `path` in `datastore` with `handles`.
    fn rule_owner(&mut self, name: &str, datastore: &str, path: &str, handles: &[Handle]) -> u64 {
        let (c, _) = self.join(name);
        self.ask(c, Some(1), owner(1, datastore, path, handles));
        self.ack_ok(c, 1);
        c
    }

    /// The result of a merge of `c`: `None` is `ok`.
    fn rule_merge(&mut self, c: u64, datastore: &str, path: &str, yaml: &str) -> Option<Code> {
        self.rule_edit(c, datastore, merge(path, yaml))
    }

    fn rule_edit(&mut self, c: u64, datastore: &str, entry: Change) -> Option<Code> {
        self.ask(c, Some(50), edit(datastore, vec![entry], false));
        // the owners accept the change
        self.agree();
        match self.take(c) {
            Message::Reply { reply, .. } => reply.result.err().map(|e| e.0),
            other => panic!("{other:?}"),
        }
    }

    /// A merge of `c` in `plain` that the owner `o` refuses: the code that `c` gets.
    fn rule_refused(&mut self, c: u64, o: u64, path: &str, yaml: &str) -> Code {
        self.ask(c, Some(50), edit("plain", vec![merge(path, yaml)], false));
        let asked = self.asked_to(o, "apply");
        self.says(o, &asked, Err((Code::Denied, "only the owner writes")));
        self.ack_err(c, 50)
    }

    fn rule_get(&mut self, c: u64, datastore: &str, path: &str) -> Option<Value> {
        let op = Operation::Get {
            datastore: datastore.into(),
            path: path.into(),
            timeout_ms: None,
            content: crate::ipc::op::Nodes::All,
            metadata: false,
        };
        self.ask(c, Some(51), op);
        match self.take(c) {
            Message::Reply { reply, .. } => reply.result.ok().flatten(),
            other => panic!("{other:?}"),
        }
    }

    fn rule_lock(&mut self, c: u64, datastore: &str) {
        let op = Operation::Lock {
            datastore: datastore.into(),
        };
        self.ask(c, Some(52), op);
        self.ack_ok(c, 52);
    }
}

const E0: &str = "/ifs/if[name=e0]";

#[test]
fn only_its_owner_writes_a_state_node() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    // without an owner, nobody writes it
    assert_eq!(
        s.rule_merge(ui, "main", "/stats/up", "1"),
        Some(Code::NotOwner)
    );
    let ifd = s.rule_owner("ifd", "main", "/stats", &[]);
    assert_eq!(s.rule_merge(ifd, "main", "/stats/up", "2"), None);
    assert_eq!(
        s.rule_merge(ui, "main", "/stats/up", "3"),
        Some(Code::NotOwner)
    );
    assert_eq!(s.rule_get(ui, "main", "/stats/up"), Some(v("2")));
}

#[test]
fn with_ignore_the_hub_drops_a_write_of_a_state_node_by_another_peer() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let ifd = s.rule_owner("ifd", "main", "/stats", &[]);
    assert_eq!(s.rule_merge(ifd, "main", "/stats/up", "2"), None);
    s.ask(
        ui,
        Some(50),
        edit("main", vec![merge("/stats/up", "3")], true),
    );
    s.ack_ok(ui, 50);
    s.none(ifd);
    assert_eq!(s.rule_get(ui, "main", "/stats/up"), Some(v("2")));
}

#[test]
fn each_peer_writes_a_configuration_node_with_an_owner_or_without_one() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    assert_eq!(s.rule_merge(ui, "main", &format!("{E0}/mtu"), "1500"), None);
    // the owner accepts the change of a client
    let ifd = s.rule_owner("ifd", "main", "/ifs", &[]);
    assert_eq!(s.rule_merge(ui, "main", &format!("{E0}/mtu"), "9000"), None);
    assert_eq!(
        s.rule_merge(ifd, "main", &format!("{E0}/mtu"), "1400"),
        None
    );
    assert_eq!(
        s.rule_get(ui, "main", &format!("{E0}/mtu")),
        Some(v("1400"))
    );
}

#[test]
fn a_state_node_below_a_configuration_node_is_of_its_owner() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let ifd = s.rule_owner("ifd", "main", "/ifs", &[]);
    assert_eq!(s.rule_merge(ui, "main", E0, "{mtu: 1500}"), None);
    // a client does not write the state in an entry, and the owner does
    assert_eq!(
        s.rule_merge(ui, "main", E0, "{oper: up}"),
        Some(Code::NotOwner)
    );
    assert_eq!(
        s.rule_merge(ui, "main", &format!("{E0}/oper"), "up"),
        Some(Code::NotOwner)
    );
    assert_eq!(s.rule_merge(ifd, "main", E0, "{oper: up}"), None);
    // the owner writes configuration and state in one entry
    assert_eq!(
        s.rule_merge(ifd, "main", E0, "{mtu: 1400, oper: down}"),
        None
    );
    assert_eq!(
        s.rule_get(ui, "main", &format!("{E0}/oper")),
        Some(v("down"))
    );
    assert_eq!(
        s.rule_get(ui, "main", &format!("{E0}/mtu")),
        Some(v("1400"))
    );
}

#[test]
fn a_replace_and_a_delete_of_a_client_keep_the_state_below() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let ifd = s.rule_owner("ifd", "main", "/ifs", &[]);
    assert_eq!(s.rule_merge(ui, "main", E0, "{mtu: 1500}"), None);
    assert_eq!(s.rule_merge(ifd, "main", &format!("{E0}/oper"), "up"), None);
    let replace = change(EditKind::Replace, E0, Some("{name: e0, mtu: 9000}"));
    assert_eq!(s.rule_edit(ui, "main", replace), None);
    assert_eq!(
        s.rule_get(ui, "main", &format!("{E0}/mtu")),
        Some(v("9000"))
    );
    assert_eq!(s.rule_get(ui, "main", &format!("{E0}/oper")), Some(v("up")));
    let delete = change(EditKind::Delete, &format!("{E0}/mtu"), None);
    assert_eq!(s.rule_edit(ui, "main", delete), None);
    assert_eq!(s.rule_get(ui, "main", &format!("{E0}/oper")), Some(v("up")));
    // a delete of a state node by a client is refused
    let delete = change(EditKind::Delete, &format!("{E0}/oper"), None);
    assert_eq!(s.rule_edit(ui, "main", delete), Some(Code::NotOwner));
}

#[test]
fn a_lock_stops_a_client_and_not_an_owner_at_its_own_paths() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let (other, _) = s.join("other");
    let ifd = s.rule_owner("ifd", "main", "/ifs", &[]);
    s.rule_lock(ui, "main");
    assert_eq!(
        s.rule_merge(other, "main", &format!("{E0}/mtu"), "1"),
        Some(Code::InUse)
    );
    // the owner tells its configuration and its state (docs/owner-edit-design.md)
    assert_eq!(s.rule_merge(ifd, "main", &format!("{E0}/mtu"), "1"), None);
    assert_eq!(s.rule_merge(ifd, "main", &format!("{E0}/oper"), "up"), None);
    // outside its paths, the owner is a client
    assert_eq!(
        s.rule_merge(ifd, "main", "/stats/up", "1"),
        Some(Code::NotOwner)
    );
    assert_eq!(s.rule_merge(ui, "main", &format!("{E0}/mtu"), "2"), None);
}

#[test]
fn without_a_schema_the_owner_of_a_path_gets_the_write_of_another_peer() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    assert_eq!(s.rule_merge(ui, "plain", "/a/x", "1"), None);
    let a = s.rule_owner("a", "plain", "/a", &[]);
    // the owner accepts the write
    assert_eq!(s.rule_merge(ui, "plain", "/a/x", "2"), None);
    assert_eq!(s.rule_get(ui, "plain", "/a/x"), Some(v("2")));
    // the owner refuses the write
    assert_eq!(s.rule_refused(ui, a, "/a/x", "5"), Code::Denied);
    assert_eq!(s.rule_get(ui, "plain", "/a/x"), Some(v("2")));
    // the owner writes its data, and the hub does not ask it
    s.ask(a, Some(50), edit("plain", vec![merge("/a/x", "3")], false));
    s.ack_ok(a, 50);
    // the other paths are open, also for the owner
    assert_eq!(s.rule_merge(ui, "plain", "/b", "1"), None);
    assert_eq!(s.rule_merge(a, "plain", "/b", "2"), None);
    s.none(a);
    // a write above the path of the owner: the owner gets its part
    assert_eq!(s.rule_merge(ui, "plain", "/", "{c: 1}"), None);
    assert_eq!(s.rule_refused(ui, a, "/", "{a: {x: 9}}"), Code::Denied);
    assert_eq!(s.rule_get(ui, "plain", "/a/x"), Some(v("3")));
}

#[test]
fn without_a_schema_a_lock_stops_the_open_paths_only() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let a = s.rule_owner("a", "plain", "/a", &[]);
    s.rule_lock(ui, "plain");
    assert_eq!(s.rule_merge(a, "plain", "/b", "1"), Some(Code::InUse));
    assert_eq!(s.rule_merge(a, "plain", "/a/x", "1"), None);
    assert_eq!(s.rule_merge(ui, "plain", "/b", "1"), None);
}

#[test]
fn an_owner_has_the_fields_for_its_state_and_for_the_changes_in_one_datastore() {
    let mut s = sim();
    let (a, _) = s.join("a");
    let mut op = owner(1, "main", "/ifs", &[Handle::Check]);
    if let Operation::Register {
        refresh_ms,
        on_lost,
        ..
    } = &mut op
    {
        *refresh_ms = Some(500);
        *on_lost = vec![LostMark::Remove];
    }
    s.ask(a, Some(1), op);
    s.ack_ok(a, 1);
    // an event comes from the owner of its path, in each datastore
    s.ask(a, Some(3), owner(3, "plain", "/a", &[]));
    s.ack_ok(a, 3);
    let event = |path: &str| Operation::Event {
        datastore: "plain".into(),
        path: path.into(),
        payload: None,
    };
    s.ask(a, Some(4), event("/a"));
    s.ack_ok(a, 4);
    s.ask(a, Some(5), event("/b"));
    assert_eq!(s.ack_err(a, 5), Code::NotOwner);
}

const EACH_OPER: &str = "/ifs/if[name=*]/oper";

/// An owner registration with `on_lost` and `refresh_ms`.
fn owners_only_node(
    path: &str,
    more: &[&str],
    on_lost: &[LostMark],
    refresh_ms: Option<u64>,
) -> Operation {
    let mut op = owner(1, "main", path, &[]);
    if let Operation::Register {
        more_paths,
        on_lost: marks,
        refresh_ms: every,
        ..
    } = &mut op
    {
        *more_paths = more.iter().map(|p| (*p).to_owned()).collect();
        *marks = on_lost.to_vec();
        *every = refresh_ms;
    }
    op
}

/// A hub with the entries `e0` and `e1` of the list, and the peer `ui`.
fn with_entries() -> (Sim, u64) {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    for name in ["e0", "e1"] {
        let path = format!("/ifs/if[name={name}]/mtu");
        assert_eq!(s.rule_merge(ui, "main", &path, "1500"), None);
    }
    (s, ui)
}

#[test]
fn an_owner_with_a_pattern_writes_the_state_nodes_that_its_path_matches() {
    let (mut s, ui) = with_entries();
    // an owner that only writes state has no handle
    let ifd = s.rule_owner("ifd", "main", EACH_OPER, &[]);
    for name in ["e0", "e1"] {
        let path = format!("/ifs/if[name={name}]/oper");
        assert_eq!(s.rule_merge(ifd, "main", &path, "up"), None);
        assert_eq!(
            s.rule_merge(ui, "main", &path, "down"),
            Some(Code::NotOwner)
        );
        assert_eq!(s.rule_get(ui, "main", &path), Some(v("up")));
    }
    // a state node that the pattern does not match has no owner
    assert_eq!(
        s.rule_merge(ifd, "main", "/stats/up", "1"),
        Some(Code::NotOwner)
    );
}

#[test]
fn the_owner_with_the_most_exact_path_writes_a_state_node() {
    let (mut s, _) = with_entries();
    let ifd = s.rule_owner("ifd", "main", EACH_OPER, &[]);
    let one = s.rule_owner("one", "main", "/ifs/if[name=e1]/oper", &[]);
    let (e0, e1) = ("/ifs/if[name=e0]/oper", "/ifs/if[name=e1]/oper");
    assert_eq!(s.rule_merge(one, "main", e1, "up"), None);
    assert_eq!(s.rule_merge(ifd, "main", e1, "down"), Some(Code::NotOwner));
    assert_eq!(s.rule_merge(ifd, "main", e0, "up"), None);
    assert_eq!(s.rule_merge(one, "main", e0, "down"), Some(Code::NotOwner));
}

#[test]
fn one_owner_registration_has_state_at_more_than_one_path() {
    let (mut s, ui) = with_entries();
    let (ifd, _) = s.join("ifd");
    s.ask(
        ifd,
        Some(1),
        owners_only_node("/stats", &[EACH_OPER], &[], None),
    );
    s.ack_ok(ifd, 1);
    assert_eq!(s.rule_merge(ifd, "main", "/stats/up", "1"), None);
    assert_eq!(
        s.rule_merge(ifd, "main", "/ifs/if[name=e0]/oper", "up"),
        None
    );
    assert_eq!(
        s.rule_merge(ui, "main", "/stats/up", "2"),
        Some(Code::NotOwner)
    );
    // the same pattern in a second registration of the peer
    s.ask(ifd, Some(2), owner(2, "main", EACH_OPER, &[]));
    assert_eq!(s.ack_err(ifd, 2), Code::BadValue);
    // another peer takes the same pattern, and then it writes the state too
    s.ask(ui, Some(3), owner(3, "main", EACH_OPER, &[]));
    s.ack_ok(ui, 3);
    assert_eq!(
        s.rule_merge(ui, "main", "/ifs/if[name=e0]/oper", "down"),
        None
    );
    assert_eq!(
        s.rule_merge(ui, "main", "/stats/up", "2"),
        Some(Code::NotOwner)
    );
}

/// The paths with a stale mark in `main`.
fn stale(s: &Sim) -> Vec<String> {
    let marks = s.hub.stores["main"].stale_marks(&[]);
    let mut texts: Vec<String> = marks.iter().map(|m| path::to_string(m)).collect();
    texts.sort();
    texts
}

#[test]
fn on_lost_is_for_each_state_node_that_a_pattern_of_the_owner_matches() {
    let (mut s, ui) = with_entries();
    let (ifd, _) = s.join("ifd");
    s.ask(ifd, Some(1), owners_only_node(EACH_OPER, &[], &[], None));
    s.ack_ok(ifd, 1);
    assert_eq!(
        s.rule_merge(ifd, "main", "/ifs/if[name=e0]/oper", "up"),
        None
    );
    assert_eq!(
        s.rule_merge(ifd, "main", "/ifs/if[name=e1]/oper", "up"),
        None
    );
    s.closed_conn(ifd);
    // the default is `stale`. The configuration of the entries has no mark.
    assert_eq!(
        stale(&s),
        ["/ifs/if[name=e0]/oper", "/ifs/if[name=e1]/oper"]
    );
    // with `remove`, the state nodes go away and the configuration stays
    let (again, _) = s.join("ifd");
    let remove = owners_only_node(EACH_OPER, &[], &[LostMark::Remove], None);
    s.ask(again, Some(1), remove);
    s.ack_ok(again, 1);
    assert_eq!(
        s.rule_merge(again, "main", "/ifs/if[name=e0]/oper", "up"),
        None
    );
    s.closed_conn(again);
    assert_eq!(s.rule_get(ui, "main", "/ifs/if[name=e0]/oper"), None);
    assert_eq!(
        s.rule_get(ui, "main", "/ifs/if[name=e0]/mtu"),
        Some(v("1500"))
    );
    // with `keep`, nothing changes
    let (kept, _) = s.join("ifd");
    s.ask(
        kept,
        Some(1),
        owners_only_node(EACH_OPER, &[], &[LostMark::Keep], None),
    );
    s.ack_ok(kept, 1);
    assert_eq!(
        s.rule_merge(kept, "main", "/ifs/if[name=e1]/oper", "down"),
        None
    );
    s.closed_conn(kept);
    assert!(stale(&s).is_empty(), "{:?}", stale(&s));
    assert_eq!(
        s.rule_get(ui, "main", "/ifs/if[name=e1]/oper"),
        Some(v("down"))
    );
}

#[test]
fn a_get_asks_an_owner_with_a_pattern_for_fresh_data() {
    let (mut s, ui) = with_entries();
    let (ifd, _) = s.join("ifd");
    s.ask(
        ifd,
        Some(1),
        owners_only_node(EACH_OPER, &[], &[], Some(1000)),
    );
    s.ack_ok(ifd, 1);
    let get = |path: &str| Operation::Get {
        datastore: "main".into(),
        path: path.into(),
        timeout_ms: None,
        content: crate::ipc::op::Nodes::All,
        metadata: false,
    };
    // at a node of the owner: the owner gets the path of the `get`
    s.ask(ui, Some(5), get("/ifs/if[name=e0]/oper"));
    let asked = s.take(ifd);
    assert!(
        matches!(
            &asked,
            Message::Request { op: Operation::OwnerGet { paths, reg: 1, .. }, .. } if paths == &["/w:ifs/if[name=e0]/oper"]
        ),
        "{asked:?}"
    );
    // a `refresh_ms` of 0 is refused, with a pattern too
    let (bad, _) = s.join("bad");
    let mut op = owners_only_node("/stats/*", &[], &[], Some(0));
    s.ask(bad, Some(1), op.clone());
    assert_eq!(s.ack_err(bad, 1), Code::BadValue);
    // a get of a configuration node asks nobody
    if let Operation::Register { refresh_ms, .. } = &mut op {
        *refresh_ms = Some(1000);
    }
    s.ask(bad, Some(2), op);
    s.ack_ok(bad, 2);
    let (other, _) = s.join("other");
    s.ask(other, Some(6), get("/ifs/if[name=e0]/mtu"));
    s.ack_ok(other, 6);
    s.none(bad);
}

#[test]
fn without_a_schema_an_owner_with_a_pattern_gets_the_writes_at_its_nodes() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let portd = s.rule_owner("portd", "plain", "/ports/*/oper", &[]);
    assert_eq!(s.rule_merge(portd, "plain", "/ports/p1/oper", "up"), None);
    assert_eq!(
        s.rule_refused(ui, portd, "/ports/p1/oper", "down"),
        Code::Denied
    );
    // a path that the pattern does not match is open, and the owner gets no request
    s.ask(
        ui,
        Some(50),
        edit("plain", vec![merge("/ports/p1/mtu", "1500")], false),
    );
    s.ack_ok(ui, 50);
    s.none(portd);
    assert_eq!(s.rule_get(ui, "plain", "/ports/p1/oper"), Some(v("up")));
    // `**` is not for an owner
    s.ask(ui, Some(1), owner(1, "plain", "/ports/**", &[]));
    assert_eq!(s.ack_err(ui, 1), Code::BadValue);
}

#[test]
fn a_get_above_an_owner_with_a_pattern_asks_it_at_the_fixed_part_of_its_path() {
    let (mut s, ui) = with_entries();
    let (ifd, _) = s.join("ifd");
    s.ask(
        ifd,
        Some(1),
        owners_only_node(EACH_OPER, &[], &[], Some(1000)),
    );
    s.ack_ok(ifd, 1);
    let get = |path: &str| Operation::Get {
        datastore: "main".into(),
        path: path.into(),
        timeout_ms: None,
        content: crate::ipc::op::Nodes::All,
        metadata: false,
    };
    s.ask(ui, Some(5), get("/ifs"));
    let asked = s.take(ifd);
    assert!(
        matches!(
            &asked,
            Message::Request { op: Operation::OwnerGet { paths, .. }, .. } if paths == &["/w:ifs/if"]
        ),
        "{asked:?}"
    );
    // a get beside the paths of the owner asks nobody
    let (other, _) = s.join("other");
    s.ask(other, Some(6), get("/stats"));
    s.ack_ok(other, 6);
    s.none(ifd);
}

const LIMITS: &str = "module v { yang-version 1.1; namespace urn:v; prefix v;
  container sys { leaf mtu { type uint16; must '. > 67'; } }
  container stats { config false; leaf up { type uint32; must '. < 10'; } }
}";

/// A hub with `main` and the schema `LIMITS`. `validate` is the setting of the datastore.
fn limits(validate: Option<&str>) -> Sim {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-hub-limits-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("v.yang"), LIMITS).unwrap();
    let mut set = crate::schema::SchemaSet::new();
    set.load_file(dir.join("v.yang")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut schemas = schemas::Schemas::default();
    schemas.sets.insert("v".into(), std::sync::Arc::new(set));
    if let Some(level) = validate {
        schemas.validate.insert("main".into(), level.into());
    }
    let cfg = HubConfig {
        datastores: vec![datastore("main", Some("v"))],
        ..HubConfig::default()
    };
    let mut s = Sim::with(HubConfig::default());
    s.hub = Hub::with_schemas(cfg, &schemas).unwrap();
    s
}

#[test]
fn a_write_of_state_by_its_owner_gets_the_syntax_check_by_default() {
    let mut s = limits(None);
    let (ui, _) = s.join("ui");
    let ifd = s.rule_owner("ifd", "main", "/stats", &[]);
    // RFC 8342 section 5.3: the state can break a constraint of the schema
    assert_eq!(s.rule_merge(ifd, "main", "/stats/up", "20"), None);
    assert_eq!(s.rule_get(ui, "main", "/stats/up"), Some(v("20")));
    // the syntax check stays: the type of the value
    assert_eq!(
        s.rule_merge(ifd, "main", "/stats/up", "many"),
        Some(Code::Invalid)
    );
    // a write of configuration gets the full check of the configuration
    assert_eq!(
        s.rule_merge(ui, "main", "/sys/mtu", "10"),
        Some(Code::Invalid)
    );
    assert_eq!(s.rule_merge(ui, "main", "/sys/mtu", "1500"), None);
}

#[test]
fn the_setting_validate_of_a_datastore_is_for_each_write() {
    let mut s = limits(Some("full"));
    let ifd = s.rule_owner("ifd", "main", "/stats", &[]);
    assert_eq!(
        s.rule_merge(ifd, "main", "/stats/up", "20"),
        Some(Code::Invalid)
    );
    assert_eq!(s.rule_merge(ifd, "main", "/stats/up", "5"), None);
    let mut s = limits(Some("syntax"));
    let (ui, _) = s.join("ui");
    assert_eq!(s.rule_merge(ui, "main", "/sys/mtu", "10"), None);
}

impl Sim {
    /// The result of a `get` of the nodes of one kind.
    fn rule_nodes(
        &mut self,
        c: u64,
        datastore: &str,
        path: &str,
        content: crate::ipc::op::Nodes,
    ) -> Result<Option<Value>, Code> {
        let op = Operation::Get {
            datastore: datastore.into(),
            path: path.into(),
            timeout_ms: None,
            content,
            metadata: false,
        };
        self.ask(c, Some(53), op);
        match self.take(c) {
            Message::Reply { reply, .. } => reply.result.map_err(|e| e.0),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_get_gives_the_configuration_or_the_state_of_a_path() {
    use crate::ipc::op::Nodes;
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let ifd = s.rule_owner("ifd", "main", "/ifs/if[name=*]/oper", &[]);
    let stats = s.rule_owner("stats", "main", "/stats", &[]);
    assert_eq!(s.rule_merge(ui, "main", E0, "mtu: 1500"), None);
    assert_eq!(
        s.rule_merge(ui, "main", "/ifs/if[name=e1]", "mtu: 9000"),
        None
    );
    assert_eq!(s.rule_merge(ifd, "main", &format!("{E0}/oper"), "up"), None);
    assert_eq!(s.rule_merge(stats, "main", "/stats/up", "7"), None);
    let mut get = |path: &str, nodes| s.rule_nodes(ui, "main", path, nodes).unwrap();
    // the configuration: no state node
    assert_eq!(
        get("/ifs", Nodes::Config),
        Some(v("if: [{mtu: 1500, name: e0}, {mtu: 9000, name: e1}]"))
    );
    assert_eq!(
        get("/", Nodes::Config),
        Some(v(
            "ifs: {if: [{mtu: 1500, name: e0}, {mtu: 9000, name: e1}]}"
        ))
    );
    // The state: the state nodes, and the keys of their list entries. An entry without
    // state is not there.
    assert_eq!(
        get("/ifs", Nodes::State),
        Some(v("if: [{name: e0, oper: up}]"))
    );
    assert_eq!(
        get("/", Nodes::State),
        Some(v("{ifs: {if: [{name: e0, oper: up}]}, stats: {up: 7}}"))
    );
    assert_eq!(get(E0, Nodes::State), Some(v("{name: e0, oper: up}")));
    assert_eq!(get(&format!("{E0}/oper"), Nodes::State), Some(v("up")));
    assert_eq!(get("/stats", Nodes::State), Some(v("up: 7")));
    // a path with nodes of the other kind only has no content
    assert_eq!(get("/stats", Nodes::Config), None);
    assert_eq!(get(&format!("{E0}/oper"), Nodes::Config), None);
    assert_eq!(get(&format!("{E0}/mtu"), Nodes::State), None);
    assert_eq!(get("/ifs/if[name=e1]", Nodes::State), None);
    assert_eq!(get(&format!("{E0}/mtu"), Nodes::Config), Some(v("1500")));
    // all nodes, as without the field
    assert_eq!(
        get(E0, Nodes::All),
        Some(v("{mtu: 1500, name: e0, oper: up}"))
    );
}

#[test]
fn a_get_of_one_kind_of_nodes_needs_a_schema() {
    use crate::ipc::op::Nodes;
    let mut s = sim();
    let (ui, _) = s.join("ui");
    assert_eq!(s.rule_merge(ui, "plain", "/a", "x: 1"), None);
    for nodes in [Nodes::Config, Nodes::State] {
        assert_eq!(s.rule_nodes(ui, "plain", "/a", nodes), Err(Code::BadValue));
    }
    assert_eq!(
        s.rule_nodes(ui, "plain", "/a", Nodes::All),
        Ok(Some(v("x: 1")))
    );
}

#[test]
fn an_entry_with_configuration_and_state_obeys_the_rules_of_the_configuration() {
    let mut s = sim();
    let ifd = s.rule_owner("ifd", "main", "/ifs", &[]);
    let copy = s.rule_owner("copy", "main", "/ifs", &[]);
    // The state of the owner does not hide the configuration in the same entry: the other
    // owner of the path gets the change (docs/owner-edit-design.md).
    for (at, yaml) in [
        ("/w:ifs/if[name=e0]", "{name: e0, oper: up, mtu: 8}"),
        ("/w:ifs/if[name=e0]/mtu", "{name: e0, mtu: 9, oper: up}"),
    ] {
        s.ask(ifd, Some(50), edit("main", vec![merge(E0, yaml)], false));
        s.ack_ok(ifd, 50);
        let fact = s.asked_to(copy, "apply");
        let paths: Vec<String> = fact.entries().into_iter().map(|e| e.1).collect();
        assert_eq!(paths, [at], "{fact:?}");
    }
    // state alone is no change for the other owner
    let state = merge(E0, "{name: e0, oper: down}");
    s.ask(ifd, Some(50), edit("main", vec![state], false));
    s.ack_ok(ifd, 50);
    s.none(copy);
}

#[test]
fn each_state_node_of_an_entry_needs_its_owner() {
    let mut s = sim();
    let ifd = s.rule_owner("ifd", "main", "/ifs", &[]);
    let _statd = s.rule_owner("statd", "main", "/stats", &[]);
    // the first state node is of `ifd`, and the second is not
    let yaml = "{ifs: {if: [{name: e0, oper: up}]}, stats: {up: 1}}";
    assert_eq!(s.rule_merge(ifd, "main", "/", yaml), Some(Code::NotOwner));
}

#[test]
fn without_a_schema_the_owner_of_an_entry_gets_a_write_with_each_spelling_of_its_path() {
    for spelling in ["/if/eth/e0", "/if/eth[name='e0']", "/if/eth[name=e0]"] {
        let mut s = sim();
        let (ui, _) = s.join("ui");
        let a = s.rule_owner("a", "plain", "/if/eth[name=e0]", &[]);
        let at = format!("{spelling}/mtu");
        assert_eq!(s.rule_refused(ui, a, &at, "9"), Code::Denied, "{spelling}");
    }
}

#[test]
fn without_a_schema_a_pattern_of_an_owner_matches_an_entry_of_a_list() {
    for pattern in ["/if/eth[name=*]/mtu", "/if/eth/*/mtu"] {
        let mut s = sim();
        let (ui, _) = s.join("ui");
        let a = s.rule_owner("a", "plain", pattern, &[]);
        let at = "/if/eth[name=e0]/mtu";
        assert_eq!(s.rule_refused(ui, a, at, "9"), Code::Denied, "{pattern}");
        // a leaf that the pattern does not match is open
        s.ask(
            ui,
            Some(50),
            edit("plain", vec![merge("/if/eth[name=e0]/up", "1")], false),
        );
        s.ack_ok(ui, 50);
        s.none(a);
    }
}
