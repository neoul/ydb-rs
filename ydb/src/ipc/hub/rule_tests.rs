//! Who writes a node: the registrations and the kind of the node decide
//! (docs/write-rule-design.md).

use super::*;
use crate::ipc::op::{Handle, Role as RegRole};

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
        write_permission: "owner".into(),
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
        preempt_grace_ms: 0,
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
        preempt: true,
        restore: false,
        refresh_ms: None,
        group: None,
        initial: true,
        tags: true,
        schema: None,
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
        match self.take(c) {
            Message::Reply { reply, .. } => reply.result.err().map(|e| e.0),
            other => panic!("{other:?}"),
        }
    }

    fn rule_get(&mut self, c: u64, datastore: &str, path: &str) -> Option<Value> {
        let op = Operation::Get {
            datastore: datastore.into(),
            path: path.into(),
            timeout_ms: None,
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
fn each_peer_writes_a_configuration_node_with_an_owner_or_without_one() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    assert_eq!(s.rule_merge(ui, "main", &format!("{E0}/mtu"), "1500"), None);
    // an owner without `check` and `apply` does not stop a client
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
fn a_lock_stops_a_client_and_not_an_owner_that_writes_its_state() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let (other, _) = s.join("other");
    let ifd = s.rule_owner("ifd", "main", "/ifs", &[]);
    s.rule_lock(ui, "main");
    assert_eq!(
        s.rule_merge(other, "main", &format!("{E0}/mtu"), "1"),
        Some(Code::InUse)
    );
    assert_eq!(
        s.rule_merge(ifd, "main", &format!("{E0}/mtu"), "1"),
        Some(Code::InUse)
    );
    assert_eq!(s.rule_merge(ifd, "main", &format!("{E0}/oper"), "up"), None);
    assert_eq!(s.rule_merge(ui, "main", &format!("{E0}/mtu"), "2"), None);
}

#[test]
fn without_a_schema_a_path_is_open_until_it_has_an_owner() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    assert_eq!(s.rule_merge(ui, "plain", "/a/x", "1"), None);
    let a = s.rule_owner("a", "plain", "/a", &[]);
    assert_eq!(s.rule_merge(ui, "plain", "/a/x", "2"), Some(Code::NotOwner));
    assert_eq!(s.rule_merge(a, "plain", "/a/x", "3"), None);
    // the other paths stay open, also for the owner
    assert_eq!(s.rule_merge(ui, "plain", "/b", "1"), None);
    assert_eq!(s.rule_merge(a, "plain", "/b", "2"), None);
    // a write above the path of the owner: its part is refused, the other part is not
    assert_eq!(s.rule_merge(ui, "plain", "/", "{c: 1}"), None);
    assert_eq!(
        s.rule_merge(ui, "plain", "/", "{a: {x: 9}}"),
        Some(Code::NotOwner)
    );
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
    let mut op = owner(
        1,
        "main",
        "/ifs",
        &[Handle::Check, Handle::Apply, Handle::Refresh],
    );
    if let Operation::Register {
        refresh_ms,
        on_lost,
        ..
    } = &mut op
    {
        *refresh_ms = Some(500);
        *on_lost = vec![crate::ipc::op::LostMark::Remove];
    }
    s.ask(a, Some(1), op);
    s.ack_ok(a, 1);
    // `check` and `apply` need a schema
    s.ask(a, Some(2), owner(2, "plain", "/a", &[Handle::Apply]));
    assert_eq!(s.ack_err(a, 2), Code::BadValue);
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
