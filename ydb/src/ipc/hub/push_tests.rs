//! An owner tells the hub a change of the configuration at its own paths
//! (docs/owner-edit-design.md).

use super::load::LOAD;
use super::txn::owner;
use super::*;
use crate::ipc::op::Handle;
use crate::ipc::session::OwnerEdit;

const MODULE: &str = "module p { yang-version 1.1; namespace urn:p; prefix p;
  container sys {
    leaf name { type string; }
    leaf mtu { type uint16; must '. > 67'; }
    leaf up { config false; type uint32; }
  }
  container other { leaf x { type string; } }
}";

/// A hub with `main` (with a schema), `plain` (without a schema), `running` (with a schema,
/// for configuration only) and its `candidate`, and the setting `owner_edit`.
fn sim(owner_edit: OwnerEdit) -> Sim {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-hub-push-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("p.yang"), MODULE).unwrap();
    let mut set = crate::schema::SchemaSet::new();
    set.load_file(dir.join("p.yang")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut schemas = schemas::Schemas::default();
    schemas.sets.insert("p".into(), std::sync::Arc::new(set));
    let datastore = |name: &str, schema: Option<&str>| Datastore {
        name: name.into(),
        schema: schema.map(str::to_owned),
        content: "all".into(),
        config_from: None,
        message_defaults: "keep".into(),
        commit_to: None,
    };
    let config = |name: &str, commit_to: Option<&str>| Datastore {
        commit_to: commit_to.map(str::to_owned),
        content: "config".into(),
        ..datastore(name, Some("p"))
    };
    let cfg = HubConfig {
        datastores: vec![
            datastore("main", Some("p")),
            datastore("plain", None),
            config("running", None),
            config("candidate", Some("running")),
        ],
        owner_edit,
        ..HubConfig::default()
    };
    Sim::of(Hub::with_schemas(cfg, &schemas).unwrap())
}

/// The reply to an `edit`: its warnings, or the code of its error.
type Pushed = Result<Vec<Fault>, Code>;

impl Sim {
    /// The peer `name`, which owns `path` of `datastore` with `handles`.
    fn push_owner(&mut self, name: &str, datastore: &str, path: &str, handles: &[Handle]) -> u64 {
        let (c, _) = self.join(name);
        self.ask(c, Some(1), owner(1, datastore, path, handles));
        self.ack_ok(c, 1);
        c
    }

    /// `c` sends a merge. No owner answers.
    fn push_send(&mut self, c: u64, datastore: &str, path: &str, yaml: &str) {
        self.ask(c, Some(60), edit(datastore, vec![merge(path, yaml)], false));
    }

    /// The reply to the `edit` of [`Sim::push_send`], which is the next message for `c`.
    #[track_caller]
    fn push_reply(&mut self, c: u64) -> Pushed {
        match self.take(c) {
            Message::Reply { reply, .. } => {
                assert_eq!(reply.id, 60);
                reply.result.map(|_| reply.warnings).map_err(|e| e.0)
            }
            other => panic!("expected the reply to an edit, got {other:?}"),
        }
    }

    /// `c` sends a merge, and its reply comes before an owner answers.
    #[track_caller]
    fn push(&mut self, c: u64, datastore: &str, path: &str, yaml: &str) -> Pushed {
        self.push_send(c, datastore, path, yaml);
        self.push_reply(c)
    }

    fn push_get(&mut self, c: u64, datastore: &str, path: &str) -> Option<Value> {
        let op = Operation::Get {
            datastore: datastore.into(),
            path: path.into(),
            timeout_ms: None,
            content: crate::ipc::op::Nodes::All,
            metadata: false,
        };
        self.ask(c, Some(61), op);
        match self.take(c) {
            Message::Reply { reply, .. } => reply.result.ok().flatten(),
            other => panic!("{other:?}"),
        }
    }

    fn push_lock(&mut self, c: u64, datastore: &str) {
        let op = Operation::Lock {
            datastore: datastore.into(),
        };
        self.ask(c, Some(62), op);
        self.ack_ok(c, 62);
    }
}

const NONE: Pushed = Ok(Vec::new());

#[test]
fn the_setting_of_a_hub_is_accept_without_another_value() {
    assert_eq!(HubConfig::default().owner_edit, OwnerEdit::Accept);
    assert_eq!(OwnerEdit::parse("accept"), Some(OwnerEdit::Accept));
    assert_eq!(OwnerEdit::parse("ask"), Some(OwnerEdit::Ask));
    assert_eq!(OwnerEdit::parse("Accept"), None);
    assert_eq!(OwnerEdit::parse(""), None);
}

#[test]
fn with_accept_the_hub_takes_a_push_at_once_and_tells_the_other_owners_the_fact() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "main", "/sys", &[Handle::Check]);
    let b = s.push_owner("b", "main", "/sys", &[Handle::Check]);
    // the reply comes before the other owner answers
    assert_eq!(s.push(a, "main", "/sys/name", "r1"), NONE);
    assert_eq!(s.push_get(ui, "main", "/sys/name"), Some(v("r1")));
    // the sender gets no request
    s.none(a);
    // the other owner gets the fact: an `apply` without a `check`
    let fact = s.asked_to(b, "apply");
    assert!(!fact.back);
    assert_eq!(fact.entries().len(), 1);
    assert_eq!(fact.entries()[0].1, "/p:sys/name");
    assert_eq!(fact.entries()[0].3, Some(v("r1")));
    // an error in its answer changes nothing
    s.says(b, &fact, Err((Code::Denied, "no")));
    s.none(a);
    s.none(b);
    assert_eq!(s.push_get(ui, "main", "/sys/name"), Some(v("r1")));
}

#[test]
fn with_accept_a_push_gets_the_small_check_and_the_full_check_gives_warnings() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "main", "/sys", &[]);
    // the type of the value is wrong: the hub refuses the push
    assert_eq!(s.push(a, "main", "/sys/mtu", "many"), Err(Code::Invalid));
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), None);
    // the value breaks a `must`: the hub takes it and tells a warning
    let warnings = s.push(a, "main", "/sys/mtu", "10").unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].code, Code::Invalid);
    let detail = warnings[0].detail.as_ref().unwrap();
    assert_eq!(detail.error_app_tag.as_deref(), Some("must-violation"));
    assert_eq!(detail.error_path.as_deref(), Some("/sys/mtu"));
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), Some(v("10")));
    // the same value from a client is an error
    assert_eq!(s.push(ui, "main", "/other/x", "t"), Err(Code::Invalid));
    // a correct value has no warning
    assert_eq!(s.push(a, "main", "/sys/mtu", "1500"), NONE);
}

#[test]
fn with_ask_the_other_owners_examine_and_apply_a_push_and_can_refuse_it() {
    let mut s = sim(OwnerEdit::Ask);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "main", "/sys", &[Handle::Check]);
    let b = s.push_owner("b", "main", "/sys", &[Handle::Check]);
    s.push_send(a, "main", "/sys/name", "r1");
    // the reply waits for the other owner
    s.none(a);
    let check = s.asked_to(b, "check");
    s.says(b, &check, Ok(()));
    let apply = s.asked_to(b, "apply");
    assert_eq!(s.push_get(ui, "main", "/sys/name"), None);
    s.says(b, &apply, Ok(()));
    assert_eq!(s.push_reply(a), NONE);
    assert_eq!(s.push_get(ui, "main", "/sys/name"), Some(v("r1")));
    // the other owner refuses: nothing changes
    s.push_send(a, "main", "/sys/name", "r2");
    let check = s.asked_to(b, "check");
    s.says(b, &check, Err((Code::Denied, "no")));
    assert_eq!(s.push_reply(a), Err(Code::Denied));
    assert_eq!(s.push_get(ui, "main", "/sys/name"), Some(v("r1")));
    s.none(a);
}

#[test]
fn with_ask_a_push_gets_the_full_check() {
    let mut s = sim(OwnerEdit::Ask);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "main", "/sys", &[]);
    assert_eq!(s.push(a, "main", "/sys/mtu", "10"), Err(Code::Invalid));
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), None);
    assert_eq!(s.push(a, "main", "/sys/mtu", "1500"), NONE);
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), Some(v("1500")));
}

#[test]
fn the_lock_of_another_peer_does_not_stop_a_push() {
    for setting in [OwnerEdit::Accept, OwnerEdit::Ask] {
        let mut s = sim(setting);
        let (ui, _) = s.join("ui");
        let (cli, _) = s.join("cli");
        let a = s.push_owner("a", "main", "/sys", &[]);
        s.push_lock(ui, "main");
        assert_eq!(s.push(a, "main", "/sys/name", "r1"), NONE);
        assert_eq!(s.push_get(ui, "main", "/sys/name"), Some(v("r1")));
        // the lock stops another client
        assert_eq!(s.push(cli, "main", "/sys/name", "r2"), Err(Code::InUse));
        // and the owner outside its paths
        assert_eq!(s.push(a, "main", "/other/x", "t"), Err(Code::InUse));
        assert_eq!(s.push_get(ui, "main", "/sys/name"), Some(v("r1")));
    }
}

#[test]
fn an_edit_with_one_entry_outside_the_paths_of_the_sender_is_the_request_of_a_client() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "main", "/sys", &[]);
    let b = s.push_owner("b", "main", "/other", &[Handle::Check]);
    let both = vec![merge("/sys/name", "r1"), merge("/other/x", "t")];
    s.ask(a, Some(60), edit("main", both.clone(), false));
    // the owner of the other path examines it, and the reply waits
    s.none(a);
    let check = s.asked_to(b, "check");
    s.says(b, &check, Err((Code::Denied, "no")));
    assert_eq!(s.push_reply(a), Err(Code::Denied));
    assert_eq!(s.push_get(ui, "main", "/sys/name"), None);
    // the full check is for all of it
    let low = vec![merge("/sys/mtu", "10"), merge("/other/x", "t")];
    s.ask(a, Some(60), edit("main", low, false));
    assert_eq!(s.push_reply(a), Err(Code::Invalid));
    // and the lock stops it
    s.push_lock(ui, "main");
    s.ask(a, Some(60), edit("main", both, false));
    assert_eq!(s.push_reply(a), Err(Code::InUse));
}

#[test]
fn a_registration_that_waits_makes_no_push() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let group = |reg| {
        let mut op = owner(reg, "main", "/sys", &[]);
        if let Operation::Register { group, .. } = &mut op {
            *group = Some("g".into());
        }
        op
    };
    let (a, _) = s.join("a");
    s.ask(a, Some(1), group(1));
    s.ack_ok(a, 1);
    let (b, _) = s.join("b");
    s.ask(b, Some(1), group(1));
    // the notice tells `b` that its registration waits
    assert!(matches!(s.take(b), Message::Notify { .. }));
    s.ack_ok(b, 1);
    s.push_lock(ui, "main");
    // `b` waits in its group: its edit is the request of a client
    assert_eq!(s.push(b, "main", "/sys/name", "r2"), Err(Code::InUse));
    assert_eq!(s.push(a, "main", "/sys/name", "r1"), NONE);
}

/// A client changes `/sys/name`, and the owner `a` has the `apply` of it.
fn in_a_change(setting: OwnerEdit) -> (Sim, u64, u64, txn::Asked) {
    let mut s = sim(setting);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "main", "/sys", &[]);
    s.ask(
        ui,
        Some(70),
        edit("main", vec![merge("/sys/name", "r1")], false),
    );
    let apply = s.asked_to(a, "apply");
    (s, ui, a, apply)
}

#[test]
fn with_accept_a_push_during_a_change_gets_a_warning_and_the_hub_asks_for_the_data_later() {
    let (mut s, ui, a, apply) = in_a_change(OwnerEdit::Accept);
    let warnings = s.push(a, "main", "/sys/mtu", "1500").unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].code, Code::InUse);
    // the hub does not take the data
    s.none(a);
    s.says(a, &apply, Ok(()));
    s.ack_ok(ui, 70);
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), None);
    // the change ended: the hub asks the sender for the path of the push
    let asked = s.refresh(a);
    assert_eq!(asked.2, "/p:sys/mtu");
    s.read_gives(a, &asked, "{sys: {mtu: 1500}}");
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), Some(v("1500")));
    assert_eq!(s.push_get(ui, "main", "/sys/name"), Some(v("r1")));
    s.none(a);
}

#[test]
fn the_hub_asks_for_the_data_of_a_push_also_after_a_change_that_failed() {
    let (mut s, ui, a, apply) = in_a_change(OwnerEdit::Accept);
    s.hub.cfg.txn_timeout_ms = 100;
    assert!(s.push(a, "main", "/sys/mtu", "1500").is_ok());
    // two pushes at one path make one request
    assert!(s.push(a, "main", "/sys/mtu", "1400").is_ok());
    s.says(a, &apply, Err((Code::Denied, "no")));
    assert_eq!(s.ack_err(ui, 70), Code::Denied);
    let asked = s.refresh(a);
    assert_eq!(asked.2, "/p:sys/mtu");
    s.none(a);
    // without an answer in the time limit, the hub keeps its data
    s.advance(s.hub.cfg.txn_timeout_ms);
    let cancel = Operation::Cancel { target: asked.1 };
    assert!(matches!(s.take(a), Message::Request { op, .. } if op == cancel));
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), None);
}

#[test]
fn with_ask_a_push_during_a_change_is_an_error() {
    let (mut s, ui, a, apply) = in_a_change(OwnerEdit::Ask);
    assert_eq!(s.push(a, "main", "/sys/mtu", "1500"), Err(Code::InUse));
    s.says(a, &apply, Ok(()));
    s.ack_ok(ui, 70);
    // the hub does not ask for the data
    s.none(a);
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), None);
}

#[test]
fn in_use_has_the_tag_of_a_lock_only_when_a_lock_is_the_cause() {
    let tag = |f: Option<Box<crate::ErrorDetail>>| f.and_then(|d| d.error_app_tag);
    // a change in work: the warning of a push, and the error of a client
    let (mut s, ui, a, apply) = in_a_change(OwnerEdit::Accept);
    let mut warnings = s.push(a, "main", "/sys/mtu", "1500").unwrap();
    assert_eq!(warnings[0].code, Code::InUse);
    assert_eq!(tag(warnings.remove(0).detail), None);
    s.push_send(ui, "main", "/sys/mtu", "1400");
    match s.take(ui) {
        Message::Reply { reply, .. } => {
            assert!(matches!(reply.result, Err((Code::InUse, _))));
            assert_eq!(tag(reply.detail), None);
        }
        other => panic!("{other:?}"),
    }
    s.says(a, &apply, Ok(()));
    // a lock: the error has the tag
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let (cli, _) = s.join("cli");
    s.push_lock(ui, "main");
    s.push_send(cli, "main", "/sys/name", "r2");
    match s.take(cli) {
        Message::Reply { reply, .. } => {
            assert!(matches!(reply.result, Err((Code::InUse, _))));
            assert_eq!(tag(reply.detail).as_deref(), Some("locked"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_write_of_state_only_is_no_push() {
    let (mut s, ui, a, apply) = in_a_change(OwnerEdit::Accept);
    // the owner writes its state at each time, without a warning
    assert_eq!(s.push(a, "main", "/sys/up", "3"), NONE);
    assert_eq!(s.push_get(ui, "main", "/sys/up"), Some(v("3")));
    s.says(a, &apply, Ok(()));
    s.ack_ok(ui, 70);
    s.none(a);
}

#[test]
fn a_replace_that_takes_configuration_away_is_a_push() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "main", "/sys", &[]);
    assert_eq!(s.push(a, "main", "/sys/name", "r1"), NONE);
    // the lock of a client does not stop a push
    s.push_lock(ui, "main");
    let send = |s: &mut Sim, yaml: &str| {
        let list = vec![change(EditKind::Replace, "/sys", Some(yaml))];
        s.ask(a, Some(60), edit("main", list, false));
        s.push_reply(a)
    };
    // the payload has state only, and the configuration goes away
    assert_eq!(send(&mut s, "{up: 1}"), NONE);
    assert_eq!(s.push_get(ui, "main", "/sys/name"), None);
    assert_eq!(s.push(a, "main", "/sys/name", "r2"), NONE);
    // the payload is empty
    assert_eq!(send(&mut s, "{}"), NONE);
    assert_eq!(s.push_get(ui, "main", "/sys/name"), None);
    // a merge with state only stays a write of state: it changes no configuration
    assert_eq!(s.push(a, "main", "/sys", "{up: 2}"), NONE);
    assert_eq!(s.push_get(ui, "main", "/sys/up"), Some(v("2")));
}

#[test]
fn without_a_schema_a_push_follows_the_setting() {
    // accept: the other owner of the path gets the fact
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "plain", "/a", LOAD);
    let b = s.push_owner("b", "plain", "/a", &[Handle::Check]);
    assert_eq!(s.push(a, "plain", "/a/x", "1"), NONE);
    assert_eq!(s.push_get(ui, "plain", "/a/x"), Some(v("1")));
    let fact = s.asked_to(b, "apply");
    assert_eq!(fact.entries()[0].1, "/a");
    assert_eq!(fact.entries()[0].3, Some(v("{x: 1}")));
    s.none(a);
    // ask: the other owner examines the push and refuses it
    let mut s = sim(OwnerEdit::Ask);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "plain", "/a", LOAD);
    let b = s.push_owner("b", "plain", "/a", &[Handle::Check]);
    s.push_send(a, "plain", "/a/x", "1");
    let check = s.asked_to(b, "check");
    s.says(b, &check, Err((Code::Denied, "no")));
    assert_eq!(s.push_reply(a), Err(Code::Denied));
    assert_eq!(s.push_get(ui, "plain", "/a/x"), None);
    // a path without an owner is no push: the lock stops it
    s.push_lock(ui, "plain");
    assert_eq!(s.push(a, "plain", "/b", "1"), Err(Code::InUse));
    // the lock does not stop the push
    s.push_send(a, "plain", "/a/y", "2");
    let check = s.asked_to(b, "check");
    s.says(b, &check, Ok(()));
    let apply = s.asked_to(b, "apply");
    s.says(b, &apply, Ok(()));
    assert_eq!(s.push_reply(a), NONE);
    assert_eq!(s.push_get(ui, "plain", "/a/y"), Some(v("2")));
}

#[test]
fn without_a_schema_an_owner_above_makes_a_push_at_the_node_of_a_more_exact_owner() {
    // accept: the hub takes it at once, and the more exact owner gets the fact
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "plain", "/a", LOAD);
    let b = s.push_owner("b", "plain", "/a/b", &[Handle::Check]);
    let c = s.push_owner("c", "plain", "/c", LOAD);
    s.push_lock(ui, "plain");
    assert_eq!(s.push(a, "plain", "/a/b/x", "1"), NONE);
    assert_eq!(s.push_get(ui, "plain", "/a/b/x"), Some(v("1")));
    let fact = s.asked_to(b, "apply");
    assert_eq!(fact.entries()[0].3, Some(v("{x: 1}")));
    // the owner below makes a push at its node, and the owner above gets the fact
    assert_eq!(s.push(b, "plain", "/a/b/y", "2"), NONE);
    s.asked_to(a, "apply");
    // an owner of another path makes no push there: the lock stops it
    assert_eq!(s.push(c, "plain", "/a/b/x", "3"), Err(Code::InUse));
    // ask: the more exact owner examines the push of the owner above
    let mut s = sim(OwnerEdit::Ask);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "plain", "/a", LOAD);
    let b = s.push_owner("b", "plain", "/a/b", &[Handle::Check]);
    s.push_lock(ui, "plain");
    s.push_send(a, "plain", "/a/b/x", "1");
    let check = s.asked_to(b, "check");
    s.says(b, &check, Err((Code::Denied, "no")));
    assert_eq!(s.push_reply(a), Err(Code::Denied));
    assert_eq!(s.push_get(ui, "plain", "/a/b/x"), None);
}

#[test]
fn without_a_schema_an_entry_at_the_path_of_another_owner_does_not_open_the_other_entries() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "plain", "/a", LOAD);
    let b = s.push_owner("b", "plain", "/a/b", LOAD);
    assert_eq!(s.push(b, "plain", "/a/b/x", "0"), NONE);
    s.asked_to(a, "apply");
    // the entry at `/a` has data of `b` in its payload: the store refuses it, also with
    // an entry at the path of `b` in the same push
    let list = vec![merge("/a", "{b: {x: 1}, c: 2}"), merge("/a/b/y", "3")];
    s.ask(a, Some(60), edit("plain", list, false));
    assert_eq!(s.push_reply(a), Err(Code::NotOwner));
    assert_eq!(s.push_get(ui, "plain", "/a/b/x"), Some(v("0")));
    assert_eq!(s.push_get(ui, "plain", "/a/b/y"), None);
    // without the data of `b` in the payload, the hub takes the two entries
    let list = vec![merge("/a", "{c: 2}"), merge("/a/b/y", "3")];
    s.ask(a, Some(60), edit("plain", list, false));
    assert_eq!(s.push_reply(a), NONE);
    assert_eq!(s.push_get(ui, "plain", "/a/b/y"), Some(v("3")));
    assert_eq!(s.push_get(ui, "plain", "/a/c"), Some(v("2")));
}

#[test]
fn the_hub_asks_again_for_the_data_of_a_push_when_a_new_change_came_before_the_answer() {
    let (mut s, ui, a, apply) = in_a_change(OwnerEdit::Accept);
    assert!(s.push(a, "main", "/sys/mtu", "1500").is_ok());
    s.says(a, &apply, Ok(()));
    s.ack_ok(ui, 70);
    let first = s.refresh(a);
    // a new change starts before the program answers
    let again = edit("main", vec![merge("/sys/name", "r2")], false);
    s.ask(ui, Some(71), again);
    let apply = s.asked_to(a, "apply");
    // this answer can be from before the new change: the hub does not use it
    s.read_gives(a, &first, "{sys: {mtu: 1500}}");
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), None);
    s.says(a, &apply, Ok(()));
    s.ack_ok(ui, 71);
    // the new change ended: the hub asks again
    let second = s.refresh(a);
    assert_eq!(second.2, "/p:sys/mtu");
    s.read_gives(a, &second, "{sys: {mtu: 1500}}");
    assert_eq!(s.push_get(ui, "main", "/sys/mtu"), Some(v("1500")));
    s.none(a);
}

#[test]
fn the_hub_asks_for_a_push_to_a_candidate_in_the_candidate_after_a_commit() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "running", "/sys", &[]);
    s.ask(a, Some(2), owner(2, "candidate", "/sys", &[]));
    s.ack_ok(a, 2);
    // the owner of the path in the candidate applies the change of the client
    s.push_send(ui, "candidate", "/sys/name", "r1");
    let apply = s.asked_to(a, "apply");
    s.says(a, &apply, Ok(()));
    assert_eq!(s.push_reply(ui), NONE);
    let commit = Operation::Commit {
        datastore: "candidate".into(),
        timeout_ms: None,
    };
    s.ask(ui, Some(63), commit);
    let apply = s.asked_to(a, "apply");
    // the commit stops a change of the candidate: the hub keeps the push
    let warnings = s.push(a, "candidate", "/sys/mtu", "1500").unwrap();
    assert_eq!(warnings[0].code, Code::InUse);
    s.says(a, &apply, Ok(()));
    s.ack_ok(ui, 63);
    match s.take(a) {
        Message::Request {
            op: Operation::OwnerGet { datastore, reg, .. },
            ..
        } => assert_eq!((datastore.as_str(), reg), ("candidate", 2)),
        other => panic!("expected a `get` in the candidate, got {other:?}"),
    }
}

impl Sim {
    /// The result of a `commit` of `candidate` by `c`. The owners accept the change.
    fn push_commit(&mut self, c: u64) -> Result<(), (Code, String)> {
        let commit = Operation::Commit {
            datastore: "candidate".into(),
            timeout_ms: None,
        };
        self.ask(c, Some(63), commit);
        self.agree();
        match self.take(c) {
            Message::Reply { reply, .. } => reply.result.map(|_| ()),
            other => panic!("expected the reply to a commit, got {other:?}"),
        }
    }

    fn push_discard(&mut self, c: u64) {
        let discard = Operation::Discard {
            datastore: "candidate".into(),
        };
        self.ask(c, Some(64), discard);
        self.ack_ok(c, 64);
    }
}

#[test]
fn a_commit_fails_after_a_push_changed_its_target() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let a = s.push_owner("a", "running", "/sys", &[]);
    assert_eq!(s.push(a, "running", "/sys/mtu", "9000"), NONE);
    // the client prepares a change with the lock, and the operator changes the device
    s.push_lock(ui, "running");
    assert_eq!(s.push(ui, "candidate", "/sys/name", "r1"), NONE);
    assert_eq!(s.push(a, "running", "/sys/mtu", "1500"), NONE);
    let (code, message) = s.push_commit(ui).unwrap_err();
    assert_eq!(code, Code::VersionMismatch);
    assert!(message.contains("`running`"), "{message}");
    // nothing changed: the value of the operator stays, and the owner got no request
    assert_eq!(s.push_get(ui, "running", "/sys/mtu"), Some(v("1500")));
    assert_eq!(s.push_get(ui, "running", "/sys/name"), None);
    assert_eq!(s.push_get(ui, "candidate", "/sys/name"), Some(v("r1")));
    s.none(a);
    // a second commit fails too
    assert_eq!(s.push_commit(ui).unwrap_err().0, Code::VersionMismatch);
    // after `discard`, the candidate has the target of now, and the client starts again
    s.push_discard(ui);
    assert_eq!(s.push_get(ui, "candidate", "/sys/mtu"), Some(v("1500")));
    assert_eq!(s.push_get(ui, "candidate", "/sys/name"), None);
    assert_eq!(s.push(ui, "candidate", "/sys/name", "r1"), NONE);
    assert_eq!(s.push_commit(ui), Ok(()));
    assert_eq!(s.push_get(ui, "running", "/sys/name"), Some(v("r1")));
    assert_eq!(s.push_get(ui, "running", "/sys/mtu"), Some(v("1500")));
}

#[test]
fn a_commit_fails_after_an_edit_of_a_client_changed_its_target() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let (cli, _) = s.join("cli");
    assert_eq!(s.push(ui, "candidate", "/sys/name", "r1"), NONE);
    assert_eq!(s.push(cli, "running", "/other/x", "t"), NONE);
    assert_eq!(s.push_commit(ui).unwrap_err().0, Code::VersionMismatch);
    assert_eq!(s.push_get(ui, "running", "/sys/name"), None);
}

#[test]
fn a_commit_succeeds_if_its_target_has_the_version_of_the_first_change() {
    let mut s = sim(OwnerEdit::Accept);
    let (ui, _) = s.join("ui");
    let (cli, _) = s.join("cli");
    // a change of the target before the first change of the candidate: it follows
    assert_eq!(s.push(cli, "running", "/other/x", "t"), NONE);
    assert_eq!(s.push(ui, "candidate", "/sys/name", "r1"), NONE);
    // a second change of the candidate keeps the version of the first one
    assert_eq!(s.push(ui, "candidate", "/sys/mtu", "1500"), NONE);
    assert_eq!(s.push_commit(ui), Ok(()));
    assert_eq!(s.push_get(ui, "running", "/sys/name"), Some(v("r1")));
    assert_eq!(s.push_get(ui, "running", "/other/x"), Some(v("t")));
    // after the commit, the candidate follows its target again
    assert_eq!(s.push(cli, "running", "/other/x", "u"), NONE);
    assert_eq!(s.push(ui, "candidate", "/sys/name", "r2"), NONE);
    assert_eq!(s.push_commit(ui), Ok(()));
    assert_eq!(s.push_get(ui, "running", "/sys/name"), Some(v("r2")));
}
