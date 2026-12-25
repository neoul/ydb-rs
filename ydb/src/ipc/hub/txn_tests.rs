//! The owners of a path examine and apply a change before the datastore has it
//! (docs/transaction-design.md).

use super::*;
use crate::ipc::op::{Difference, DifferenceOp as DeltaOp};
use crate::ipc::op::{Handle, LostMark, OwnerState, Role as RegRole};

const MODULE: &str = r#"module d { yang-version 1.1; namespace urn:d; prefix d;
  container sys {
    leaf name { type string; }
    leaf mtu { type uint16; }
  }
  container clock {
    leaf zone { type string; }
    leaf ticks { config false; type uint32; }
  }
  container ports {
    list port {
      key name;
      leaf name { type string; }
      leaf id { type uint32; }
      action reset;
    }
  }
  container extra {
    leaf-list dns { type string; }
    anydata blob;
  }
  container if {
    list eth { key name; ordered-by user;
      leaf name { type string; }
      leaf mtu { type uint16; }
      container stats { config false; leaf rx { type uint32; } leaf tx { type uint32; } }
    }
    list port { key name;
      leaf name { type string; }
      leaf mtu { type uint16; }
      leaf rx { config false; type uint32; }
      leaf peer { type leafref { path '../../port/name'; } }
    }
  }
  container cond {
    leaf mode { type string; }
    leaf speed { when '../mode = "fast"'; type uint32; }
    choice link { leaf wire { type string; } leaf radio { type string; } }
  }
}"#;

fn datastore(name: &str, schema: Option<&str>) -> Datastore {
    Datastore {
        name: name.into(),
        schema: schema.map(str::to_owned),
        content: "all".into(),
        config_from: None,
        message_defaults: "keep".into(),
        commit_to: None,
    }
}

/// A hub with `running` (each peer writes it, with a schema), `plain` (each peer writes it,
/// without a schema) and `main` (only the owner writes it).
pub(super) fn sim_with(change: impl FnOnce(&mut HubConfig)) -> Sim {
    sim_saved(change, None)
}

/// [`sim_with`], and with `save` the hub keeps `running` in that directory.
pub(super) fn sim_saved(
    change: impl FnOnce(&mut HubConfig),
    save: Option<std::path::PathBuf>,
) -> Sim {
    let spec = |dir| schemas::SaveSpec {
        dir: Some(dir),
        ..schemas::SaveSpec::default()
    };
    hub_saved(change, save.map(spec)).map(Sim::of).unwrap()
}

/// The hub of [`sim_with`], with the settings `save` of the saved data of `running`.
pub(super) fn hub_saved(
    change: impl FnOnce(&mut HubConfig),
    save: Option<schemas::SaveSpec>,
) -> Result<Hub, String> {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("ydb-hub-txn-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("d.yang"), MODULE).unwrap();
    let mut set = crate::schema::SchemaSet::new();
    set.load_file(dir.join("d.yang")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let mut schemas = schemas::Schemas::default();
    schemas.sets.insert("d".into(), std::sync::Arc::new(set));
    if let Some(spec) = save {
        schemas.save.insert("running".into(), spec);
    }
    let mut cfg = HubConfig {
        datastores: vec![
            Datastore {
                content: "config".into(),
                ..datastore("running", Some("d"))
            },
            datastore("plain", None),
            datastore("main", None),
            Datastore {
                commit_to: Some("running".into()),
                content: "config".into(),
                ..datastore("candidate", Some("d"))
            },
        ],
        ..HubConfig::default()
    };
    change(&mut cfg);
    Hub::with_schemas(cfg, &schemas)
}

impl Sim {
    pub(super) fn of(hub: Hub) -> Sim {
        let mut s = Sim::with(HubConfig::default());
        s.hub = hub;
        s
    }
}

pub(super) fn sim() -> Sim {
    sim_with(|_| {})
}

/// An owner registration of `path` in `datastore` with `handles`.
pub(super) fn owner(reg: u64, datastore: &str, path: &str, handles: &[Handle]) -> Operation {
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

fn call(datastore: &str, path: &str) -> Operation {
    Operation::Call {
        reg: None,
        datastore: datastore.into(),
        path: path.into(),
        timeout_ms: None,
        payload: None,
    }
}

#[test]
fn an_owner_registers_in_a_datastore_that_each_peer_writes() {
    let mut s = sim();
    let (a, _) = s.join("a");
    let (ui, _) = s.join("ui");
    for (n, handles) in [
        (1, vec![]),
        (2, vec![Handle::Check]),
        (3, vec![Handle::Call]),
        (4, vec![]),
    ] {
        s.ask(
            a,
            Some(n),
            owner(n, "running", &format!("/ports/port[name=p{n}]"), &handles),
        );
        s.ack_ok(a, n);
        // it gets no notice of its state
        s.none(a);
    }
    // an owner gets the write of another peer as `apply`
    s.ask(
        ui,
        Some(9),
        edit(
            "running",
            vec![merge("/ports/port[name=p4]/id", "4")],
            false,
        ),
    );
    applies(&mut s, a);
    s.ack_ok(ui, 9);
    // a call goes to the owner of the path that handles `call`
    s.ask(a, Some(5), owner(5, "plain", "/svc", &[Handle::Call]));
    s.ack_ok(a, 5);
    s.ask(a, Some(6), owner(6, "plain", "/other", &[]));
    s.ack_ok(a, 6);
    s.none(a);
    s.ask(ui, Some(10), call("plain", "/svc/reset"));
    let m = s.take(a);
    let to_owner = matches!(
        &m,
        Message::Request {
            op: Operation::Call { reg: Some(5), .. },
            ..
        }
    );
    assert!(to_owner, "{m:?}");
    s.ask(ui, Some(11), call("plain", "/other/reset"));
    assert_eq!(s.ack_err(ui, 11), Code::NoOwner);
    s.ask(ui, Some(12), call("plain", "/nobody"));
    assert_eq!(s.ack_err(ui, 12), Code::NoOwner);
}

#[test]
fn a_registration_that_breaks_a_rule_of_check_and_apply_is_refused() {
    let mut s = sim();
    let (a, _) = s.join("a");
    let with = |mut op: Operation, change: &dyn Fn(&mut Operation)| {
        change(&mut op);
        op
    };
    let apply = || owner(1, "running", "/sys", &[]);
    let bad = [
        // the time between two requests is 1 or more
        with(apply(), &|op| {
            if let Operation::Register { refresh_ms, .. } = op {
                *refresh_ms = Some(0);
            }
        }),
        // not built (docs/register-design.md)
        with(apply(), &|op| {
            if let Operation::Register { on_lost, .. } = op {
                *on_lost = vec![LostMark::Refuse];
            }
        }),
        // a path that the schema does not have
        owner(1, "running", "/nothing", &[]),
    ];
    for op in bad {
        let text = format!("{op:?}");
        s.ask(a, Some(8), op);
        assert_eq!(s.ack_err(a, 8), Code::BadValue, "{text}");
        s.none(a);
    }
    // An owner that applies can have the field for its state: `on_lost`.
    let again = with(apply(), &|op| {
        if let Operation::Register { on_lost, .. } = op {
            *on_lost = vec![LostMark::Keep];
        }
    });
    s.ask(a, Some(1), again);
    s.ack_ok(a, 1);
    s.none(a);
}

#[test]
fn an_owner_that_leaves_a_datastore_that_each_peer_writes_marks_no_data() {
    let mut s = sim();
    let (a, _) = s.join("a");
    let (ui, _) = s.join("ui");
    s.ask(a, Some(1), owner(1, "running", "/sys", &[Handle::Call]));
    s.ack_ok(a, 1);
    s.ask(
        ui,
        Some(2),
        edit("running", vec![merge("/sys/mtu", "1500")], false),
    );
    applies(&mut s, a);
    s.ack_ok(ui, 2);
    s.ask(ui, Some(3), watch("running", "/sys/**", true, true, None));
    s.ack_ok(ui, 3);
    s.notices_to_synced(ui);
    s.closed_conn(a);
    // no `stale` notice, and the content has no mark
    s.none(ui);
    let get = Operation::Get {
        datastore: "running".into(),
        path: "/sys".into(),
        timeout_ms: None,
        content: crate::ipc::op::Nodes::All,
        metadata: false,
    };
    s.ask(ui, Some(4), get);
    match s.take(ui) {
        Message::Reply { reply, .. } => assert!(reply.stale.is_empty(), "{reply:?}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_time_limit_of_an_edit_and_of_a_commit_is_1_to_60000() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let timed = |ms| {
        let mut op = edit("running", vec![merge("/sys/mtu", "1500")], false);
        if let Operation::Edit { timeout_ms, .. } = &mut op {
            *timeout_ms = Some(ms);
        }
        op
    };
    for ms in [0, 60_001] {
        s.ask(ui, Some(1), timed(ms));
        assert_eq!(s.ack_err(ui, 1), Code::BadValue, "{ms}");
        let commit = Operation::Commit {
            datastore: "running".into(),
            timeout_ms: Some(ms),
        };
        s.ask(ui, Some(2), commit);
        assert_eq!(s.ack_err(ui, 2), Code::BadValue, "{ms}");
    }
    s.ask(ui, Some(3), timed(60_000));
    s.ack_ok(ui, 3);
    // the limits are the same for an owner that writes its own data
    let (a, _) = s.join("a");
    s.ask(a, Some(1), owner(1, "main", "/x", &[]));
    s.ack_ok(a, 1);
    let mut op = edit("main", vec![merge("/x", "1")], false);
    if let Operation::Edit { timeout_ms, .. } = &mut op {
        *timeout_ms = Some(0);
    }
    s.ask(a, Some(2), op);
    assert_eq!(s.ack_err(a, 2), Code::BadValue);
}

/// What the hub asked an owner.
#[derive(Debug)]
pub(super) struct Asked {
    op: &'static str,
    id: u64,
    from: String,
    reg: u64,
    datastore: String,
    timeout_ms: u64,
    /// The differences of the request, with the tags of their values.
    changes: Vec<Difference>,
    /// The request takes a change back.
    pub(super) back: bool,
}

impl Asked {
    /// The differences, each as text: the operation, the path, the old and the new value
    /// without tags.
    pub(super) fn entries(&self) -> Vec<(DeltaOp, String, Option<Value>, Option<Value>)> {
        let plain = |v: &Option<Value>| v.as_ref().map(Value::untagged);
        let text = |d: &Difference| (d.op, d.path.clone(), plain(&d.old), plain(&d.new));
        self.changes.iter().map(text).collect()
    }
}

pub(super) const APPLY: &[Handle] = &[];

impl Sim {
    /// A peer that owns `path` of `running` with `handles` and `priority`.
    pub(super) fn taker(
        &mut self,
        name: &str,
        path: &str,
        handles: &[Handle],
        priority: i64,
    ) -> u64 {
        let (c, _) = self.join(name);
        self.own_more(c, 1, path, handles, priority);
        c
    }

    fn own_more(&mut self, c: u64, reg: u64, path: &str, handles: &[Handle], priority: i64) {
        let mut op = owner(reg, "running", path, handles);
        if let Operation::Register { priority: p, .. } = &mut op {
            *p = priority;
        }
        self.ask(c, Some(reg), op);
        self.ack_ok(c, reg);
    }

    /// The next message for `c`, which is a `check` or an `apply`.
    #[track_caller]
    fn asked(&mut self, c: u64) -> Asked {
        let m = self.take(c);
        let Message::Request {
            id: Some(id),
            from: Some(from),
            op,
        } = m
        else {
            panic!("no request of the hub: {m:?}");
        };
        let name = match &op {
            Operation::Check { .. } => "check",
            Operation::Apply { .. } => "apply",
            other => panic!("not for a change: {other:?}"),
        };
        let (reg, datastore, timeout_ms, changes, back) = match op {
            Operation::Check {
                reg,
                datastore,
                timeout_ms,
                changes,
            } => (reg, datastore, timeout_ms, changes, false),
            Operation::Apply {
                reg,
                datastore,
                timeout_ms,
                changes,
                back,
            } => (reg, datastore, timeout_ms, changes, back),
            _ => unreachable!(),
        };
        Asked {
            op: name,
            id,
            from,
            reg,
            datastore,
            timeout_ms,
            changes,
            back,
        }
    }

    /// The next message for `c`, which takes the change of `first` back: an `apply` with
    /// `back` and each difference of `first` the other way.
    #[track_caller]
    fn taken_back(&mut self, c: u64, first: &Asked) -> Asked {
        let back = self.asked_to(c, "apply");
        assert_ne!(back.id, first.id);
        assert!(
            back.reg == first.reg && back.back && !first.back,
            "{back:?}"
        );
        let by_path = |mut all: Vec<Difference>| {
            all.sort_by(|a, b| a.path.cmp(&b.path));
            all
        };
        let other_way = first.changes.iter().map(Difference::back).collect();
        assert_eq!(by_path(back.changes.clone()), by_path(other_way));
        back
    }

    /// [`Sim::asked`], which must be `op`.
    #[track_caller]
    pub(super) fn asked_to(&mut self, c: u64, op: &str) -> Asked {
        let a = self.asked(c);
        assert_eq!(a.op, op, "{a:?}");
        a
    }

    /// The owner `c` answers `asked`.
    pub(super) fn says(&mut self, c: u64, asked: &Asked, result: Result<(), (Code, &str)>) {
        let reply = Reply {
            id: asked.id,
            result: result.map(|_| None).map_err(|(c, m)| (c, m.to_owned())),
            detail: None,
            stale: Vec::new(),
            version: None,
            unrefreshed: Vec::new(),
            metadata: None,
        };
        let to = Some(asked.from.clone());
        self.send(c, &Message::Reply { to, reply });
    }

    /// The next message for `c`, which is the `cancel` of `asked`.
    #[track_caller]
    fn cancelled(&mut self, c: u64, asked: &Asked) {
        let m = self.take(c);
        let cancel = matches!(
            &m,
            Message::Request { op: Operation::Cancel { target }, .. } if *target == asked.id
        );
        assert!(cancel, "{m:?}");
    }

    /// The content of `datastore` at `path`.
    pub(super) fn now_at(&mut self, c: u64, datastore: &str, path: &str) -> Option<Value> {
        let op = Operation::Get {
            datastore: datastore.into(),
            path: path.into(),
            timeout_ms: None,
            content: crate::ipc::op::Nodes::All,
            metadata: false,
        };
        self.ask(c, Some(99), op);
        match self.take(c) {
            Message::Reply {
                reply: Reply { result: Ok(v), .. },
                ..
            } => v,
            other => panic!("{other:?}"),
        }
    }

    /// An `edit` of `datastore` that merges `yaml` at `path`.
    pub(super) fn put(&mut self, c: u64, id: u64, datastore: &str, path: &str, yaml: &str) {
        self.ask(c, Some(id), edit(datastore, vec![merge(path, yaml)], false));
    }
}

/// A hub with the client `ui` and `mtu: 1500` in `running`.
pub(super) fn base() -> (Sim, u64) {
    base_with(4000)
}

/// [`base`] with the time `ms` for the owners. A peer of [`Sim`] has a lease of 2 s, so a
/// test that lets the time pass uses a short time.
pub(super) fn base_with(ms: u64) -> (Sim, u64) {
    let mut s = sim_with(|cfg| cfg.txn_timeout_ms = ms);
    let (ui, _) = s.join("ui");
    s.put(ui, 1, "running", "/sys", "{name: r1, mtu: 1500}");
    s.ack_ok(ui, 1);
    (s, ui)
}

#[test]
fn an_edit_at_a_path_without_an_owner_works_as_before() {
    let (mut s, ui) = base();
    let b = s.taker("b", "/ports", APPLY, 0);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    s.ack_ok(ui, 2);
    s.none(b);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
}

#[test]
fn an_owner_gets_apply_with_old_and_new_and_the_edit_waits_for_its_ok() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    assert_eq!((asked.reg, asked.datastore.as_str()), (1, "running"));
    assert_eq!(asked.from, s.hub.cfg.hub_id);
    // the leaf that changes only, not the leaf that stays
    assert!((1..=4000).contains(&asked.timeout_ms), "{asked:?}");
    let want = (
        DeltaOp::Modified,
        "/d:sys/mtu".to_owned(),
        Some(v("1500")),
        Some(v("9000")),
    );
    assert_eq!(asked.entries(), vec![want]);
    s.none(ui);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    s.none(a);
}

#[test]
fn the_datastore_and_the_subscribers_change_only_after_each_ok() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    let (w, _) = s.join("w");
    s.ask(w, Some(1), watch("running", "/sys/**", false, true, None));
    s.ack_ok(w, 1);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    s.none(w);
    assert_eq!(s.now_at(w, "running", "/sys/mtu"), Some(v("1500")));
    s.says(a, &asked, Ok(()));
    assert!(matches!(s.take(w), Message::Notify { reg: 1, .. }));
    assert_eq!(s.now_at(w, "running", "/sys/mtu"), Some(v("9000")));
}

#[test]
fn appliers_get_apply_in_the_order_of_priority() {
    let (mut s, ui) = base();
    let low = s.taker("low", "/sys/name", APPLY, 5);
    let high = s.taker("high", "/sys/mtu", APPLY, 10);
    s.put(ui, 2, "running", "/sys", "{name: r2, mtu: 9000}");
    let first = s.asked_to(high, "apply");
    s.none(low);
    s.says(high, &first, Ok(()));
    s.none(ui);
    let second = s.asked_to(low, "apply");
    s.says(low, &second, Ok(()));
    s.ack_ok(ui, 2);
}

#[test]
fn appliers_with_the_same_priority_get_apply_at_the_same_time() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys/mtu", APPLY, 3);
    let b = s.taker("b", "/sys/name", APPLY, 3);
    let both = vec![merge("/sys/mtu", "9000"), merge("/sys/name", "r9")];
    s.ask(ui, Some(2), edit("running", both, false));
    let to_a = s.asked_to(a, "apply");
    let to_b = s.asked_to(b, "apply");
    assert_ne!(to_a.id, to_b.id);
    s.says(b, &to_b, Ok(()));
    s.none(ui);
    s.says(a, &to_a, Ok(()));
    s.ack_ok(ui, 2);
}

#[test]
fn an_error_of_an_applier_takes_the_change_back_from_the_others_and_reaches_the_client() {
    let (mut s, ui) = base();
    let high = s.taker("high", "/sys/mtu", APPLY, 10);
    let same = s.taker("same", "/sys/name", APPLY, 5);
    let bad = s.taker("bad", "/ports/port[name=p1]", APPLY, 5);
    let last = s.taker("last", "/ports/port[name=p2]", APPLY, 1);
    let all = vec![
        merge("/sys/mtu", "9000"),
        merge("/sys/name", "r9"),
        merge("/ports/port[name=p1]", "{id: 1}"),
        merge("/ports/port[name=p2]", "{id: 2}"),
    ];
    s.ask(ui, Some(2), edit("running", all, false));
    let first = s.asked_to(high, "apply");
    s.says(high, &first, Ok(()));
    let to_same = s.asked_to(same, "apply");
    let to_bad = s.asked_to(bad, "apply");
    s.says(
        bad,
        &to_bad,
        Err((Code::Invalid, "the port has no such mtu")),
    );
    // the owner that did not answer gives up its apply, then takes it back
    s.cancelled(same, &to_same);
    let back_same = s.taken_back(same, &to_same);
    // the owner of the step before waits for it
    s.none(high);
    s.none(ui);
    s.says(same, &back_same, Ok(()));
    let back_high = s.taken_back(high, &first);
    s.none(ui);
    s.says(high, &back_high, Ok(()));
    match s.take(ui) {
        Message::Reply { reply, .. } => {
            let want = (Code::Invalid, "the port has no such mtu".to_owned());
            assert_eq!((reply.id, reply.result), (2, Err(want)));
        }
        other => panic!("{other:?}"),
    }
    s.none(last);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    // the datastore takes the next edit
    s.put(ui, 3, "running", "/sys/mtu", "1400");
    s.asked_to(high, "apply");
}

#[test]
fn an_applier_that_refused_does_not_take_the_change_back() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    s.says(a, &asked, Err((Code::Denied, "no")));
    assert_eq!(s.ack_err(ui, 2), Code::Denied);
    s.none(a);
}

#[test]
fn a_check_comes_before_each_apply_and_its_error_ends_the_edit_with_no_apply() {
    let (mut s, ui) = base();
    let both = s.taker("both", "/sys/mtu", &[Handle::Check], 0);
    let judge = s.taker("judge", "/sys/name", &[Handle::Check], 9);
    let two = vec![merge("/sys/mtu", "9000"), merge("/sys/name", "r9")];
    s.ask(ui, Some(2), edit("running", two, false));
    let c1 = s.asked_to(both, "check");
    let c2 = s.asked_to(judge, "check");
    assert_eq!(c1.entries().len(), 1);
    s.says(both, &c1, Ok(()));
    s.none(both);
    s.says(judge, &c2, Ok(()));
    // the owner with the higher priority applies first
    let first = s.asked_to(judge, "apply");
    s.none(both);
    s.says(judge, &first, Ok(()));
    let apply = s.asked_to(both, "apply");
    assert_eq!(apply.changes, c1.changes);
    s.none(judge);
    s.says(both, &apply, Ok(()));
    s.ack_ok(ui, 2);
    // an error of a check
    let two = vec![merge("/sys/mtu", "1400"), merge("/sys/name", "r8")];
    s.ask(ui, Some(3), edit("running", two, false));
    let c1 = s.asked_to(both, "check");
    let c2 = s.asked_to(judge, "check");
    s.says(judge, &c2, Err((Code::Invalid, "too small")));
    assert_eq!(s.ack_err(ui, 3), Code::Invalid);
    s.cancelled(both, &c1);
    s.none(both);
    s.none(judge);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
}

#[test]
fn an_owner_gets_only_the_entries_at_its_path() {
    let (mut s, ui) = base();
    let sys = s.taker("sys", "/sys", APPLY, 0);
    let id = s.taker("id", "/ports/port[name=p1]/id", APPLY, 0);
    let other = s.taker("other", "/ports/port[name=p2]", APPLY, 0);
    let edits = vec![
        merge("/sys/mtu", "9000"),
        merge("/ports/port[name=p1]", "{id: 7}"),
    ];
    s.ask(ui, Some(2), edit("running", edits, false));
    let to_sys = s.asked_to(sys, "apply");
    let to_id = s.asked_to(id, "apply");
    let mtu = (
        DeltaOp::Modified,
        "/d:sys/mtu".to_owned(),
        Some(v("1500")),
        Some(v("9000")),
    );
    assert_eq!(to_sys.entries(), vec![mtu]);
    // the entry of the list is new, and the owner of a leaf of it gets the leaf
    let leaf = (
        DeltaOp::Created,
        "/d:ports/port[name=p1]/id".to_owned(),
        None,
        Some(v("7")),
    );
    assert_eq!(to_id.entries(), vec![leaf]);
    s.none(other);
    s.says(sys, &to_sys, Ok(()));
    s.says(id, &to_id, Ok(()));
    s.ack_ok(ui, 2);
}

#[test]
fn an_owner_gets_the_node_that_the_change_removes_at_another_path() {
    // RFC 7950 §8.2: a node whose `when` is false after the change goes. No entry of the
    // request names it.
    let (mut s, ui) = base();
    s.ask(
        ui,
        Some(2),
        edit(
            "running",
            vec![merge("/cond", "{mode: fast, speed: 9}")],
            false,
        ),
    );
    s.ack_ok(ui, 2);
    let speed = s.taker("speed", "/cond/speed", APPLY, 0);
    let other = s.taker("other", "/sys", APPLY, 0);
    s.ask(
        ui,
        Some(3),
        edit("running", vec![merge("/cond/mode", "slow")], false),
    );
    let asked = s.asked_to(speed, "apply");
    let gone = (
        DeltaOp::Deleted,
        "/d:cond/speed".to_owned(),
        Some(v("9")),
        None,
    );
    assert_eq!(asked.entries(), vec![gone]);
    // an owner of a path that the change does not touch gets no request
    s.none(other);
    s.says(speed, &asked, Ok(()));
    s.ack_ok(ui, 3);
}

#[test]
fn an_owner_gets_the_node_that_another_case_of_a_choice_removes() {
    // RFC 7950 §7.9: a node of one case removes the nodes of the other cases.
    let (mut s, ui) = base();
    s.ask(
        ui,
        Some(2),
        edit("running", vec![merge("/cond/wire", "w0")], false),
    );
    s.ack_ok(ui, 2);
    let wire = s.taker("wire", "/cond/wire", APPLY, 0);
    s.ask(
        ui,
        Some(3),
        edit("running", vec![merge("/cond/radio", "r0")], false),
    );
    let asked = s.asked_to(wire, "apply");
    let gone = (
        DeltaOp::Deleted,
        "/d:cond/wire".to_owned(),
        Some(v("w0")),
        None,
    );
    assert_eq!(asked.entries(), vec![gone]);
    s.says(wire, &asked, Ok(()));
    s.ack_ok(ui, 3);
}

#[test]
fn a_candidate_without_changes_gets_what_an_edit_of_its_target_changed() {
    let (mut s, ui) = base();
    let put = |s: &mut Sim, id: u64, path: &str, yaml: &str| {
        s.ask(
            ui,
            Some(id),
            edit("running", vec![merge(path, yaml)], false),
        );
        s.ack_ok(ui, id);
    };
    put(&mut s, 2, "/cond", "{mode: fast, speed: 9, wire: w0}");
    put(&mut s, 3, "/ports/port[name=p1]", "{id: 1}");
    assert_eq!(s.now_at(ui, "candidate", "/cond/speed"), Some(v("9")));
    // RFC 7950 §8.2: the edit removes `speed` and `wire`, which it does not name
    put(&mut s, 4, "/cond", "{mode: slow, radio: r0}");
    assert_eq!(s.now_at(ui, "candidate", "/cond/speed"), None);
    assert_eq!(s.now_at(ui, "candidate", "/cond/wire"), None);
    assert_eq!(s.now_at(ui, "candidate", "/cond/radio"), Some(v("r0")));
    // a removal, and a `replace`
    s.ask(
        ui,
        Some(5),
        edit(
            "running",
            vec![change(EditKind::Delete, "/ports/port[name=p1]", None)],
            false,
        ),
    );
    s.ack_ok(ui, 5);
    assert_eq!(s.now_at(ui, "candidate", "/ports/port[name=p1]"), None);
    let replace = change(EditKind::Replace, "/sys", Some("{name: r7}"));
    s.ask(ui, Some(6), edit("running", vec![replace], false));
    s.ack_ok(ui, 6);
    assert_eq!(
        s.now_at(ui, "candidate", "/sys"),
        s.now_at(ui, "running", "/sys")
    );
    assert_eq!(s.now_at(ui, "candidate", "/sys/mtu"), None);
}

#[test]
fn a_candidate_with_changes_does_not_get_what_an_edit_of_its_target_changed() {
    let (mut s, ui) = base();
    s.ask(
        ui,
        Some(2),
        edit("candidate", vec![merge("/sys/name", "mine")], false),
    );
    s.ack_ok(ui, 2);
    s.ask(
        ui,
        Some(3),
        edit("running", vec![merge("/sys/mtu", "9000")], false),
    );
    s.ack_ok(ui, 3);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
    assert_eq!(s.now_at(ui, "candidate", "/sys/mtu"), Some(v("1500")));
    assert_eq!(s.now_at(ui, "candidate", "/sys/name"), Some(v("mine")));
}

#[test]
fn an_edit_that_changes_nothing_asks_no_owner() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    s.put(ui, 2, "running", "/sys/mtu", "1500");
    s.ack_ok(ui, 2);
    s.none(a);
}

#[test]
fn the_peer_of_the_edit_is_not_asked() {
    let (mut s, _) = base();
    let a = s.taker("a", "/sys/mtu", APPLY, 0);
    let b = s.taker("b", "/sys/name", APPLY, 0);
    let both = vec![merge("/sys/mtu", "9000"), merge("/sys/name", "r9")];
    s.ask(a, Some(2), edit("running", both, false));
    let asked = s.asked_to(b, "apply");
    s.none(a);
    s.says(b, &asked, Ok(()));
    s.ack_ok(a, 2);
}

#[test]
fn another_edit_during_a_transaction_is_in_use() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    let (other, _) = s.join("other");
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    // an edit of the datastore, also at another path, and an edit of its candidate
    s.put(other, 3, "running", "/ports/port[name=p1]", "{id: 1}");
    assert_eq!(s.ack_err(other, 3), Code::InUse);
    s.put(other, 4, "candidate", "/sys/name", "r2");
    assert_eq!(s.ack_err(other, 4), Code::InUse);
    for (id, op) in [
        (
            5,
            Operation::Commit {
                datastore: "candidate".into(),
                timeout_ms: None,
            },
        ),
        (
            6,
            Operation::Discard {
                datastore: "candidate".into(),
            },
        ),
    ] {
        s.ask(other, Some(id), op);
        assert_eq!(s.ack_err(other, id), Code::InUse);
    }
    // a datastore without a transaction takes an edit
    s.put(other, 7, "plain", "/x", "1");
    s.ack_ok(other, 7);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    s.put(other, 8, "running", "/ports/port[name=p1]", "{id: 1}");
    s.ack_ok(other, 8);
}

#[test]
fn an_applier_that_does_not_answer_in_time_is_cancelled_and_the_edit_is_timeout() {
    let (mut s, ui) = base_with(400);
    let a = s.taker("a", "/sys", APPLY, 0);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    s.advance(399);
    s.none(a);
    s.advance(1);
    s.cancelled(a, &asked);
    let back = s.taken_back(a, &asked);
    s.none(ui);
    s.says(a, &back, Ok(()));
    assert_eq!(s.ack_err(ui, 2), Code::Timeout);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    // an owner that does not answer the second apply: the client waits for the time once more
    s.put(ui, 3, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    s.advance(400);
    s.cancelled(a, &asked);
    let back = s.taken_back(a, &asked);
    s.advance(399);
    s.none(ui);
    s.advance(1);
    s.cancelled(a, &back);
    assert_eq!(s.ack_err(ui, 3), Code::Timeout);
}

#[test]
fn an_applier_whose_connection_ends_gives_owner_lost_and_the_others_take_the_change_back() {
    let (mut s, ui) = base();
    let high = s.taker("high", "/sys/mtu", APPLY, 10);
    let low = s.taker("low", "/sys/name", APPLY, 5);
    let both = vec![merge("/sys/mtu", "9000"), merge("/sys/name", "r9")];
    s.ask(ui, Some(2), edit("running", both, false));
    let first = s.asked_to(high, "apply");
    s.says(high, &first, Ok(()));
    s.asked_to(low, "apply");
    s.closed_conn(low);
    let back = s.taken_back(high, &first);
    s.none(ui);
    s.says(high, &back, Ok(()));
    assert_eq!(s.ack_err(ui, 2), Code::OwnerLost);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
}

#[test]
fn a_late_reply_is_ignored() {
    let (mut s, ui) = base_with(400);
    let a = s.taker("a", "/sys", APPLY, 0);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    s.advance(400);
    s.cancelled(a, &asked);
    let back = s.taken_back(a, &asked);
    // the reply to the apply comes after its time
    s.says(a, &asked, Ok(()));
    s.none(ui);
    s.says(a, &back, Ok(()));
    assert_eq!(s.ack_err(ui, 2), Code::Timeout);
    s.says(a, &back, Ok(()));
    s.says(a, &asked, Ok(()));
    s.none(ui);
    s.none(a);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    // a reply of a peer that is not the owner
    s.put(ui, 3, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    s.says(ui, &asked, Ok(()));
    s.none(ui);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 3);
}

#[test]
fn the_time_limit_of_the_request_replaces_that_of_the_hub() {
    let mut s = sim_with(|cfg| cfg.txn_timeout_ms = 700);
    let (ui, _) = s.join("ui");
    let a = s.taker("a", "/sys", APPLY, 0);
    // the time of the hub
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    assert_eq!(asked.timeout_ms, 700);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    // the time of the request
    let mut op = edit("running", vec![merge("/sys/mtu", "1400")], false);
    if let Operation::Edit { timeout_ms, .. } = &mut op {
        *timeout_ms = Some(100);
    }
    s.ask(ui, Some(3), op);
    let asked = s.asked_to(a, "apply");
    assert_eq!(asked.timeout_ms, 100);
    s.advance(100);
    s.cancelled(a, &asked);
    let back = s.taken_back(a, &asked);
    assert_eq!(back.timeout_ms, 100);
}

#[test]
fn a_change_set_larger_than_the_frame_of_an_owner_is_bad_value_and_asks_no_owner() {
    let (mut s, ui) = base();
    let big = s.taker("big", "/sys/mtu", APPLY, 9);
    let (small, _) = s.join_with("small", 1024);
    s.own_more(small, 1, "/sys/name", APPLY, 0);
    let name = "n".repeat(2000);
    let both = vec![merge("/sys/mtu", "9000"), merge("/sys/name", &name)];
    s.ask(ui, Some(2), edit("running", both, false));
    assert_eq!(s.ack_err(ui, 2), Code::BadValue);
    s.none(big);
    s.none(small);
    assert_eq!(s.now_at(ui, "running", "/sys/name"), Some(v("r1")));
    // a change that fits goes on
    s.put(ui, 3, "running", "/sys/mtu", "1400");
    s.asked_to(big, "apply");
}

#[test]
fn the_client_that_leaves_does_not_stop_the_transaction() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    let (other, _) = s.join("other");
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    s.closed_conn(ui);
    s.none(a);
    s.says(a, &asked, Ok(()));
    assert_eq!(s.now_at(other, "running", "/sys/mtu"), Some(v("9000")));
}

#[test]
fn a_commit_of_a_candidate_asks_the_owners_of_the_target() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    // an edit of the candidate asks nobody
    s.put(ui, 2, "candidate", "/sys/mtu", "9000");
    s.ack_ok(ui, 2);
    s.none(a);
    let commit = Operation::Commit {
        datastore: "candidate".into(),
        timeout_ms: Some(250),
    };
    s.ask(ui, Some(3), commit);
    let asked = s.asked_to(a, "apply");
    assert_eq!(
        (asked.datastore.as_str(), asked.timeout_ms),
        ("running", 250)
    );
    let want = (
        DeltaOp::Modified,
        "/d:sys/mtu".to_owned(),
        Some(v("1500")),
        Some(v("9000")),
    );
    assert_eq!(asked.entries(), vec![want]);
    s.none(ui);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 3);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
    // the candidate has no changes now, so it follows its target
    s.put(ui, 4, "running", "/sys/name", "r9");
    let asked = s.asked_to(a, "apply");
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 4);
    assert_eq!(s.now_at(ui, "candidate", "/sys/name"), Some(v("r9")));
}

#[test]
fn a_commit_that_an_owner_refuses_keeps_the_candidate_and_the_target() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    s.put(ui, 2, "candidate", "/sys/mtu", "9000");
    s.ack_ok(ui, 2);
    let commit = || Operation::Commit {
        datastore: "candidate".into(),
        timeout_ms: None,
    };
    s.ask(ui, Some(3), commit());
    let asked = s.asked_to(a, "apply");
    s.says(a, &asked, Err((Code::Invalid, "no")));
    assert_eq!(s.ack_err(ui, 3), Code::Invalid);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    assert_eq!(s.now_at(ui, "candidate", "/sys/mtu"), Some(v("9000")));
    // the next commit asks again
    s.ask(ui, Some(4), commit());
    let asked = s.asked_to(a, "apply");
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 4);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
}

#[test]
fn a_commit_and_a_discard_during_a_transaction_of_the_candidate_are_in_use() {
    let (mut s, ui) = base();
    let (c, _) = s.join("c");
    s.ask(c, Some(1), owner(1, "candidate", "/sys", APPLY));
    s.ack_ok(c, 1);
    let (other, _) = s.join("other");
    s.put(ui, 2, "candidate", "/sys/name", "r2");
    let asked = s.asked_to(c, "apply");
    // the candidate must keep the edit that its owner applies now
    let commit = Operation::Commit {
        datastore: "candidate".into(),
        timeout_ms: None,
    };
    s.ask(other, Some(3), commit.clone());
    assert_eq!(s.ack_err(other, 3), Code::InUse);
    let discard = Operation::Discard {
        datastore: "candidate".into(),
    };
    s.ask(other, Some(4), discard);
    assert_eq!(s.ack_err(other, 4), Code::InUse);
    s.says(c, &asked, Ok(()));
    s.ack_ok(ui, 2);
    // after the transaction, the commit has the edit
    s.ask(other, Some(5), commit);
    s.ack_ok(other, 5);
    assert_eq!(s.now_at(ui, "running", "/sys/name"), Some(v("r2")));
}

#[test]
fn a_lock_during_a_transaction_is_in_use() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    let (other, _) = s.join("other");
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    // the datastore changes when the owner answers, so no peer gets the lock now
    for (id, datastore) in [(3, "running"), (4, "candidate")] {
        let datastore = datastore.into();
        s.ask(other, Some(id), Operation::Lock { datastore });
        assert_eq!(s.ack_err(other, id), Code::InUse);
    }
    // a datastore without a transaction gives its lock
    let datastore = "plain".into();
    s.ask(other, Some(5), Operation::Lock { datastore });
    s.ack_ok(other, 5);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    let datastore = "running".into();
    s.ask(other, Some(6), Operation::Lock { datastore });
    s.ack_ok(other, 6);
}

#[test]
fn a_change_that_the_disk_refuses_after_the_applies_gives_the_client_storage_failed() {
    use crate::ipc::hub::persist::{write_batch, Job};
    let dir = std::env::temp_dir().join(format!("ydb-hub-txn-save-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut s = sim_saved(|_| {}, Some(dir.clone()));
    // another thread saves, and the test does its work
    let (tx, jobs) = std::sync::mpsc::channel();
    s.hub.save_later(tx, true);
    let mut broken = std::collections::HashSet::new();
    let mut write_out = |s: &mut Sim| {
        let jobs: Vec<Job> = jobs.try_iter().collect();
        let results = write_batch(&mut broken, jobs);
        let outs = s.hub.saved(&results, s.now);
        s.absorb(outs);
    };
    let (ui, _) = s.join("ui");
    s.put(ui, 1, "running", "/sys/mtu", "1500");
    write_out(&mut s);
    s.ack_ok(ui, 1);
    let a = s.taker("a", "/sys", APPLY, 0);
    write_out(&mut s);
    // from now on, no record goes into the log
    let file = std::fs::File::open(dir.join("log")).unwrap();
    s.hub.stores.get_mut("running").unwrap().files().log = std::sync::Arc::new(file);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    s.says(a, &asked, Ok(()));
    // the reply waits for the disk, as that of an edit without owners
    s.none(ui);
    write_out(&mut s);
    assert_eq!(s.ack_err(ui, 2), Code::StorageFailed);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_owner_path_without_content_before_gets_no_old() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/ports", APPLY, 0);
    let b = s.taker("b", "/sys/mtu", APPLY, -1);
    let two = vec![
        merge("/ports/port[name=p1]", "{id: 1}"),
        merge("/sys/mtu", "9000"),
    ];
    s.ask(ui, Some(2), edit("running", two, false));
    let asked = s.asked_to(a, "apply");
    let path = "/d:ports/port[name=p1]".to_owned();
    let entry = Some(v("{id: 1, name: p1}"));
    let made = (DeltaOp::Created, path.clone(), None, entry.clone());
    assert_eq!(asked.entries(), [made]);
    // the owner that takes it back gets no new content
    s.says(a, &asked, Ok(()));
    let to_b = s.asked_to(b, "apply");
    s.says(b, &to_b, Err((Code::Invalid, "no")));
    let back = s.taken_back(a, &asked);
    assert_eq!(back.entries(), [(DeltaOp::Deleted, path, entry, None)]);
    s.says(a, &back, Ok(()));
    assert_eq!(s.ack_err(ui, 2), Code::Invalid);
}

#[test]
fn an_owner_path_without_content_after_gets_no_new() {
    let (mut s, ui) = base();
    s.put(ui, 2, "running", "/ports/port[name=p1]", "{id: 1}");
    s.ack_ok(ui, 2);
    let a = s.taker("a", "/ports/port[name=p1]", APPLY, 0);
    let delete = change(EditKind::Delete, "/ports/port[name=p1]", None);
    s.ask(ui, Some(3), edit("running", vec![delete], false));
    let asked = s.asked_to(a, "apply");
    let path = "/d:ports/port[name=p1]".to_owned();
    let gone = (DeltaOp::Deleted, path, Some(v("{id: 1, name: p1}")), None);
    assert_eq!(asked.entries(), [gone]);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 3);
}

#[test]
fn an_owner_whose_content_stays_gets_no_request() {
    let (mut s, ui) = base();
    let near = s.taker("near", "/sys/name", APPLY, 0);
    let ports = s.taker("ports", "/ports", APPLY, 0);
    let above = s.taker("above", "/sys", APPLY, 0);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let asked = s.asked_to(above, "apply");
    s.none(near);
    s.none(ports);
    s.says(above, &asked, Ok(()));
    s.ack_ok(ui, 2);
}

#[test]
fn a_value_of_a_difference_has_the_tags_of_the_lists_in_it() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let a = s.plain_taker("a", "/", APPLY);
    // the mapping above the list is there before the entry comes
    s.put(ui, 1, "plain", "/ports/n", "1");
    let asked = s.asked_to(a, "apply");
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 1);
    let sub = Value::Tagged("!ydb!list:name".into(), Box::new(v("[{name: s1}]")));
    let entry = Change {
        kind: EditKind::Merge,
        path: "/ports/port[name=p1]".into(),
        payload: Some(Value::Map(vec![("sub".into(), sub)])),
    };
    s.ask(ui, Some(2), edit("plain", vec![entry], false));
    let asked = s.asked_to(a, "apply");
    let [made] = asked.changes.as_slice() else {
        panic!("{asked:?}");
    };
    assert_eq!(made.path, "/ports/port[name=p1]", "{made:?}");
    // the entry is one difference, and the list in it has its tag
    let new = made.new.as_ref().unwrap();
    assert!(!matches!(new, Value::Tagged(..)), "{new:?}");
    assert!(
        matches!(new.get("sub"), Some(Value::Tagged(tag, _)) if tag == "!ydb!list:name"),
        "{new:?}"
    );
    // a leaf has no tag
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    s.put(ui, 3, "plain", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    assert!(!asked.changes[0].new.as_ref().unwrap().has_tag());
}

#[test]
fn a_container_without_presence_that_is_empty_is_no_content() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    let all = change(EditKind::Delete, "/sys/name", None);
    let rest = change(EditKind::Delete, "/sys/mtu", None);
    s.ask(ui, Some(2), edit("running", vec![all, rest], false));
    let asked = s.asked_to(a, "apply");
    let ops: Vec<DeltaOp> = asked.entries().iter().map(|e| e.0).collect();
    assert_eq!(ops, [DeltaOp::Deleted, DeltaOp::Deleted], "{asked:?}");
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    // and the first leaf of it is new
    s.put(ui, 3, "running", "/sys/mtu", "1400");
    let asked = s.asked_to(a, "apply");
    let made = (
        DeltaOp::Created,
        "/d:sys/mtu".to_owned(),
        None,
        Some(v("1400")),
    );
    assert_eq!(asked.entries(), [made]);
}

#[test]
fn a_list_without_entries_is_no_content() {
    let (mut s, ui) = base();
    s.put(ui, 2, "running", "/ports", "{port: [{name: p1}]}");
    s.ack_ok(ui, 2);
    let a = s.taker("a", "/ports", APPLY, 0);
    s.ask(
        ui,
        Some(3),
        edit(
            "running",
            vec![change(EditKind::Delete, "/ports/port[name=p1]", None)],
            false,
        ),
    );
    let asked = s.asked_to(a, "apply");
    let path = "/d:ports/port[name=p1]".to_owned();
    let gone = (DeltaOp::Deleted, path, Some(v("{name: p1}")), None);
    assert_eq!(asked.entries(), [gone]);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 3);
}

// -- an owner with more than one path, or with a pattern (docs/register-design.md) -----

/// An owner registration of `running` with `paths`.
fn owner_of(reg: u64, paths: &[&str], handles: &[Handle]) -> Operation {
    let mut op = owner(reg, "running", paths[0], handles);
    if let Operation::Register { more_paths, .. } = &mut op {
        *more_paths = paths[1..].iter().map(|p| (*p).to_owned()).collect();
    }
    op
}

impl Sim {
    /// A peer that applies the changes at `paths` of `running`.
    fn taker_with_paths(&mut self, name: &str, paths: &[&str]) -> u64 {
        let (c, _) = self.join(name);
        self.ask(c, Some(1), owner_of(1, paths, APPLY));
        self.ack_ok(c, 1);
        c
    }
}

/// The differences of a request: the path, the old and the new value of each.
fn nodes(asked: &Asked) -> Vec<(&str, Option<Value>, Option<Value>)> {
    let plain = |v: &Option<Value>| v.as_ref().map(Value::untagged);
    let mut all = Vec::new();
    for c in &asked.changes {
        all.push((c.path.as_str(), plain(&c.old), plain(&c.new)));
    }
    all
}

#[test]
fn an_owner_with_paths_gets_one_request_with_the_nodes_that_change() {
    let (mut s, ui) = base();
    s.put(
        ui,
        2,
        "running",
        "/ports",
        "{port: [{name: p1, id: 1}, {name: p2, id: 2}]}",
    );
    s.ack_ok(ui, 2);
    let a = s.taker_with_paths("a", &["/ports/port[name=*]/id", "/sys/mtu"]);
    let list = vec![
        change(EditKind::Merge, "/sys/name", Some("r2")),
        change(EditKind::Merge, "/sys/mtu", Some("9000")),
        change(EditKind::Merge, "/ports/port[name=p2]/id", Some("20")),
        change(EditKind::Merge, "/ports/port[name=p3]", Some("{id: 3}")),
    ];
    s.ask(ui, Some(3), edit("running", list, false));
    let asked = s.asked_to(a, "apply");
    // The order is that of the paths of the registration. The name of the system and the
    // entry `p1` are not there.
    assert_eq!(
        nodes(&asked),
        [
            ("/d:ports/port[name=p2]/id", Some(v("2")), Some(v("20"))),
            ("/d:ports/port[name=p3]/id", None, Some(v("3"))),
            ("/d:sys/mtu", Some(v("1500")), Some(v("9000"))),
        ]
    );
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 3);
}

#[test]
fn an_owner_with_paths_gets_no_request_for_a_change_of_other_nodes() {
    let (mut s, ui) = base();
    let a = s.taker_with_paths("a", &["/ports/port[name=*]/id", "/sys/mtu"]);
    s.put(ui, 2, "running", "/sys/name", "r2");
    s.ack_ok(ui, 2);
    // an entry without the leaf of the path
    s.put(ui, 3, "running", "/ports/port[name=p1]", "{}");
    s.ack_ok(ui, 3);
    s.none(a);
}

#[test]
fn an_owner_of_each_entry_of_a_list_gets_the_differences_of_the_entries() {
    let (mut s, ui) = base();
    s.put(
        ui,
        2,
        "running",
        "/ports",
        "{port: [{name: p1, id: 1}, {name: p2, id: 2}]}",
    );
    s.ack_ok(ui, 2);
    let a = s.taker_with_paths("a", &["/ports/port[name=*]"]);
    let list = vec![
        change(EditKind::Merge, "/ports/port[name=p1]/id", Some("10")),
        change(EditKind::Delete, "/ports/port[name=p2]", None),
    ];
    s.ask(ui, Some(3), edit("running", list, false));
    let asked = s.asked_to(a, "apply");
    assert_eq!(
        nodes(&asked),
        [
            ("/d:ports/port[name=p2]", Some(v("{id: 2, name: p2}")), None),
            ("/d:ports/port[name=p1]/id", Some(v("1")), Some(v("10"))),
        ]
    );
    // an entry that goes is one difference, and a leaf of an entry that stays is one
    let found: Vec<_> = asked.entries().into_iter().map(|e| (e.0, e.1)).collect();
    assert!(found.contains(&(DeltaOp::Modified, "/d:ports/port[name=p1]/id".to_owned())));
    assert!(found.contains(&(DeltaOp::Deleted, "/d:ports/port[name=p2]".to_owned())));
    assert_eq!(found.len(), 2);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 3);
}

#[test]
fn a_change_that_the_hub_takes_back_has_each_node_the_other_way() {
    let (mut s, ui) = base();
    let a = s.taker_with_paths("a", &["/sys/mtu", "/sys/name"]);
    let last = s.taker("last", "/ports", APPLY, -1);
    let edits = vec![
        merge("/sys", "{name: r2, mtu: 9000}"),
        merge("/ports/port[name=p1]", "{id: 1}"),
    ];
    s.ask(ui, Some(2), edit("running", edits, false));
    let first = s.asked_to(a, "apply");
    assert_eq!(first.changes.len(), 2);
    s.says(a, &first, Ok(()));
    let asked = s.asked_to(last, "apply");
    s.says(last, &asked, Err((Code::Invalid, "no")));
    let back = s.taken_back(a, &first);
    s.says(a, &back, Ok(()));
    assert_eq!(s.ack_err(ui, 2), Code::Invalid);
}

#[test]
fn an_owner_with_paths_and_an_owner_of_a_path_take_part_in_the_order_of_priority() {
    let (mut s, ui) = base();
    let low = s.taker_with_paths("low", &["/sys/*"]);
    let high = s.taker("high", "/ports", APPLY, 5);
    let edits = vec![
        merge("/sys/mtu", "9000"),
        merge("/ports/port[name=p1]", "{id: 1}"),
    ];
    s.ask(ui, Some(2), edit("running", edits, false));
    let first = s.asked_to(high, "apply");
    s.none(low);
    s.says(high, &first, Ok(()));
    let second = s.asked_to(low, "apply");
    assert_eq!(
        nodes(&second),
        [("/d:sys/mtu", Some(v("1500")), Some(v("9000")))]
    );
    s.says(low, &second, Ok(()));
    s.ack_ok(ui, 2);
}

#[test]
fn a_registration_with_paths_that_breaks_a_rule_is_refused() {
    let mut s = sim();
    let (a, _) = s.join("a");
    let with = |mut op: Operation, change: &dyn Fn(&mut Operation)| {
        change(&mut op);
        op
    };
    let two = || owner_of(1, &["/sys/mtu", "/sys/name"], APPLY);
    let bad = [
        // `**` names nothing more than the path before it
        owner_of(1, &["/sys/**"], APPLY),
        // two paths that can match one node
        owner_of(1, &["/sys", "/sys/mtu"], APPLY),
        owner_of(
            1,
            &["/ports/port[name=*]", "/ports/port[name=p1]/id"],
            APPLY,
        ),
        owner_of(1, &["/sys/mtu", "/sys/mtu"], APPLY),
        // a path that the schema does not have, and a text that is no path
        owner_of(1, &["/sys/mtu", "/sys/other"], APPLY),
        owner_of(1, &["/nothing[name=*]"], APPLY),
        owner_of(1, &["/sys/mtu", "sys"], APPLY),
        // more than one path without the role `owner`: a path that the schema does not have
        with(owner_of(1, &["/sys/mtu", "/sys/other"], &[]), &|op| {
            if let Operation::Register { roles, .. } = op {
                *roles = vec![RegRole::Subscriber];
            }
        }),
        with(two(), &|op| {
            if let Operation::Register { refresh_ms, .. } = op {
                *refresh_ms = Some(0);
            }
        }),
    ];
    for op in bad {
        let shown = format!("{op:?}");
        s.ask(a, Some(1), op);
        assert_eq!(s.ack_err(a, 1), Code::BadValue, "{shown}");
    }
    // a number of a registration is used one time
    s.ask(a, Some(1), two());
    s.ack_ok(a, 1);
    s.ask(a, Some(1), two());
    assert_eq!(s.ack_err(a, 1), Code::BadValue);
    s.ask(a, Some(1), owner(1, "running", "/ports", APPLY));
    assert_eq!(s.ack_err(a, 1), Code::BadValue);
    // a path without a pattern in a list of one is a registration as before
    s.ask(a, Some(2), owner_of(2, &["/ports"], &[Handle::Call]));
    s.ack_ok(a, 2);
}

#[test]
fn a_registration_with_paths_ends_with_unregister_and_with_the_connection() {
    let (mut s, ui) = base();
    let a = s.taker_with_paths("a", &["/sys/mtu", "/sys/name"]);
    let b = s.taker_with_paths("b", &["/sys/*"]);
    s.ask(a, Some(5), Operation::Unregister { reg: 1 });
    s.ack_ok(a, 5);
    s.ask(a, Some(6), Operation::Unregister { reg: 1 });
    assert_eq!(s.ack_err(a, 6), Code::BadValue);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    applies(&mut s, b);
    s.ack_ok(ui, 2);
    s.none(a);
    // the path of an owner that is lost is closed (docs/owner-load-design.md)
    s.closed_conn(b);
    s.put(ui, 3, "running", "/sys/mtu", "1400");
    assert_eq!(s.ack_err(ui, 3), Code::OwnerLost);
}

// -- a call to an owner with a pattern (docs/register-design.md) -----------------------

impl Sim {
    /// A peer with one registration of `running` at `paths` with `handles` and `priority`.
    fn owner_with_paths(&mut self, name: &str, paths: &[&str], handles: &[Handle], p: i64) -> u64 {
        let (c, _) = self.join(name);
        let mut op = owner_of(1, paths, handles);
        if let Operation::Register { priority, .. } = &mut op {
            *priority = p;
        }
        self.ask(c, Some(1), op);
        self.ack_ok(c, 1);
        c
    }

    /// The next message for `c` is a call at `path`.
    #[track_caller]
    fn called(&mut self, c: u64, path: &str) {
        let m = self.take(c);
        let found = match &m {
            Message::Request {
                op: Operation::Call { reg, path, .. },
                ..
            } => Some((*reg, path.clone())),
            _ => None,
        };
        assert_eq!(found, Some((Some(1), path.to_owned())), "{m:?}");
    }
}

const CALL: &[Handle] = &[Handle::Call];

/// `base` with the ports `p1` and `p2`. An action needs its list entry.
fn with_ports() -> (Sim, u64) {
    let (mut s, ui) = base();
    let ports = "{port: [{name: p1, id: 1}, {name: p2, id: 2}]}";
    s.put(ui, 90, "running", "/ports", ports);
    s.ack_ok(ui, 90);
    (s, ui)
}

#[test]
fn a_call_goes_to_an_owner_with_a_pattern() {
    let (mut s, ui) = with_ports();
    let a = s.owner_with_paths("a", &["/ports/port[name=*]"], CALL, 0);
    s.ask(ui, Some(2), call("running", "/ports/port[name=p1]/reset"));
    s.called(a, "/d:ports/port[name=p1]/reset");
    s.ask(ui, Some(3), call("running", "/ports/port[name=p2]/reset"));
    s.called(a, "/d:ports/port[name=p2]/reset");
    // the pattern does not match the list
    s.ask(ui, Some(4), call("running", "/ports/port"));
    assert_eq!(s.ack_err(ui, 4), Code::NoOwner);
    // an owner with a pattern and without `call` gets no call
    let (mut s, ui) = with_ports();
    let b = s.owner_with_paths("b", &["/ports/port[name=*]"], APPLY, 0);
    s.ask(ui, Some(2), call("running", "/ports/port[name=p1]/reset"));
    assert_eq!(s.ack_err(ui, 2), Code::NoOwner);
    s.none(b);
}

#[test]
fn a_call_goes_to_the_owner_with_the_most_exact_path() {
    let (mut s, ui) = with_ports();
    let list = s.owner_with_paths("list", &["/ports"], CALL, 9);
    let each = s.owner_with_paths("each", &["/ports/port[name=*]"], CALL, 0);
    let one = s.owner_with_paths("one", &["/ports/port[name=p1]"], CALL, -5);
    // a fixed step comes before a pattern step
    s.ask(ui, Some(2), call("running", "/ports/port[name=p1]/reset"));
    s.called(one, "/d:ports/port[name=p1]/reset");
    // the longer path comes before the shorter one
    s.ask(ui, Some(3), call("running", "/ports/port[name=p2]/reset"));
    s.called(each, "/d:ports/port[name=p2]/reset");
    s.none(list);
    // without the owner, the next one gets the call
    s.closed_conn(each);
    s.ask(ui, Some(7), call("running", "/ports/port[name=p2]/reset"));
    s.called(list, "/d:ports/port[name=p2]/reset");
}

#[test]
fn an_owner_with_a_pattern_and_without_call_hides_no_owner_from_a_call() {
    let (mut s, ui) = with_ports();
    let list = s.owner_with_paths("list", &["/ports"], CALL, 0);
    let each = s.owner_with_paths("each", &["/ports/port[name=*]"], APPLY, 0);
    s.ask(ui, Some(2), call("running", "/ports/port[name=p1]/reset"));
    s.called(list, "/d:ports/port[name=p1]/reset");
    s.none(each);
}

#[test]
fn list_peers_gives_the_paths_of_an_owner_with_a_pattern() {
    let (mut s, ui) = with_ports();
    s.owner_with_paths("each", &["/ports/port[name=*]", "/sys/mtu"], APPLY, 3);
    let op = Operation::ListPeers {
        name: Some("each".into()),
    };
    s.ask(ui, Some(9), op);
    let Message::Reply { reply, .. } = s.take(ui) else {
        panic!()
    };
    let text = crate::ipc::wire::emit(&reply.result.unwrap().unwrap());
    let want = "paths:\n          - \"/ports/port[name=*]\"\n          - /sys/mtu\n        \
                roles:\n          - owner\n        priority: 3\n";
    assert!(text.contains(want), "{text}");
}

/// [`owner`] with a group.
fn grouped(reg: u64, path: &str, name: Option<&str>) -> Operation {
    let mut op = owner(reg, "running", path, APPLY);
    if let Operation::Register { group, .. } = &mut op {
        *group = name.map(str::to_owned);
    }
    op
}

#[test]
fn a_pattern_is_for_each_group_and_the_second_peer_of_a_group_waits() {
    let (mut s, ui) = base();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), grouped(1, "/ports/port[name=*]", Some("x")));
    s.ack_ok(a, 1);
    // another group, and no group
    s.ask(b, Some(1), grouped(1, "/ports/port[name=*]", Some("y")));
    s.ack_ok(b, 1);
    s.ask(ui, Some(1), grouped(1, "/ports/port[name=*]", None));
    s.ack_ok(ui, 1);
    // the same group, and a more exact path of another group
    let (c, _) = s.join("c");
    s.ask(c, Some(2), grouped(2, "/ports/port[name=*]", Some("x")));
    // the second peer of the group waits, and the hub tells it
    assert!(matches!(
        s.take(c),
        Message::Notify {
            reg: 2,
            notice: Notice::Owner {
                state: OwnerState::Waiting,
                ..
            }
        }
    ));
    s.ack_ok(c, 2);
    s.ask(ui, Some(4), grouped(4, "/ports/port[name=p1]", None));
    s.ack_ok(ui, 4);
    s.ask(ui, Some(3), grouped(3, "/ports/port[name=*]/id", Some("z")));
    s.ack_ok(ui, 3);
}

#[test]
fn only_the_active_peer_of_a_group_examines_and_applies() {
    let (mut s, ui) = base();
    let in_group = |mut op: Operation| {
        if let Operation::Register { group, .. } = &mut op {
            *group = Some("g".into());
        }
        op
    };
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), in_group(owner(1, "running", "/sys", APPLY)));
    s.ack_ok(a, 1);
    s.ask(b, Some(1), in_group(owner(1, "running", "/sys", APPLY)));
    assert!(matches!(s.take(b), Message::Notify { .. }));
    s.ack_ok(b, 1);
    // an owner with paths waits too
    s.ask(
        b,
        Some(2),
        in_group(owner_of(2, &["/ports/port[name=*]"], APPLY)),
    );
    assert!(matches!(s.take(b), Message::Notify { reg: 2, .. }));
    s.ack_ok(b, 2);
    let edits = vec![
        merge("/sys/mtu", "9000"),
        merge("/ports/port[name=p1]", "{id: 1}"),
    ];
    s.ask(ui, Some(2), edit("running", edits.clone(), false));
    let asked = s.asked_to(a, "apply");
    s.none(b);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    // `b` is active after `a`, with all its registrations
    s.closed_conn(a);
    for reg in [1, 2] {
        assert!(matches!(
            s.take(b),
            Message::Notify { reg: r, notice: Notice::Owner { state: OwnerState::First, .. } } if r == reg
        ));
    }
    let edits = vec![
        merge("/sys/mtu", "1400"),
        merge("/ports/port[name=p2]", "{id: 2}"),
    ];
    s.ask(ui, Some(3), edit("running", edits, false));
    let first = s.asked_to(b, "apply");
    let second = s.asked_to(b, "apply");
    s.says(b, &first, Ok(()));
    s.says(b, &second, Ok(()));
    s.ack_ok(ui, 3);
}

// -- `check` and `apply` in a datastore without a schema (docs/write-rule-design.md) ------

impl Sim {
    /// A peer that owns `path` of `plain` with `handles`.
    fn plain_taker(&mut self, name: &str, path: &str, handles: &[Handle]) -> u64 {
        let (c, _) = self.join(name);
        self.ask(c, Some(1), owner(1, "plain", path, handles));
        self.ack_ok(c, 1);
        c
    }
}

#[test]
fn without_a_schema_an_owner_that_applies_gets_the_change_of_another_peer() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let a = s.plain_taker("a", "/sys", APPLY);
    // the owner writes its path, and the hub does not ask it
    s.put(a, 2, "plain", "/sys", "{mtu: 1500, name: r1}");
    s.ack_ok(a, 2);
    s.put(ui, 3, "plain", "/sys/mtu", "9000");
    let asked = s.asked_to(a, "apply");
    assert_eq!((asked.reg, asked.datastore.as_str()), (1, "plain"));
    assert_eq!(
        nodes(&asked),
        [("/sys/mtu", Some(v("1500")), Some(v("9000")))]
    );
    // the datastore changes after the answer
    s.none(ui);
    assert_eq!(s.now_at(a, "plain", "/sys/mtu"), Some(v("1500")));
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 3);
    assert_eq!(s.now_at(ui, "plain", "/sys/mtu"), Some(v("9000")));
}

#[test]
fn without_a_schema_an_owner_that_examines_refuses_the_change_of_another_peer() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let a = s.plain_taker("a", "/sys", &[Handle::Check]);
    s.put(a, 2, "plain", "/sys/mtu", "1500");
    s.ack_ok(a, 2);
    s.put(ui, 3, "plain", "/sys/mtu", "10");
    let asked = s.asked_to(a, "check");
    s.says(a, &asked, Err((Code::Invalid, "the mtu is too small")));
    assert_eq!(s.ack_err(ui, 3), Code::Invalid);
    assert_eq!(s.now_at(ui, "plain", "/sys/mtu"), Some(v("1500")));
}

#[test]
fn without_a_schema_a_change_above_the_path_of_an_owner_goes_to_it() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let a = s.plain_taker("a", "/sys", APPLY);
    let ports = s.plain_taker("ports", "/ports/*", APPLY);
    s.put(
        ui,
        3,
        "plain",
        "/",
        "{sys: {mtu: 9000}, ports: {p1: {speed: 10}}, free: 1}",
    );
    // each owner gets its nodes: the pattern gives the node that it matches
    let (first, second) = (s.asked_to(a, "apply"), s.asked_to(ports, "apply"));
    // without a schema a mapping is a node, and one that comes is one entry
    assert_eq!(nodes(&first), [("/sys", None, Some(v("{mtu: 9000}")))]);
    assert_eq!(
        nodes(&second),
        [("/ports/p1", None, Some(v("{speed: 10}")))]
    );
    s.says(a, &first, Ok(()));
    s.says(ports, &second, Ok(()));
    s.ack_ok(ui, 3);
    let all = "{free: 1, ports: {p1: {speed: 10}}, sys: {mtu: 9000}}";
    assert_eq!(s.now_at(ui, "plain", "/"), Some(v(all)));
}

#[test]
fn a_registration_that_waits_gets_no_request() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, 0);
    // `g1` is the active peer of the group, and `g2` waits at a path that `g1` does not have
    let in_group = |reg: u64, path: &str| {
        let mut op = owner(reg, "running", path, APPLY);
        if let Operation::Register { group, .. } = &mut op {
            *group = Some("g".into());
        }
        op
    };
    let (g1, _) = s.join("g1");
    s.ask(g1, Some(1), in_group(1, "/ports"));
    s.ack_ok(g1, 1);
    let (g2, _) = s.join("g2");
    s.ask(g2, Some(1), in_group(1, "/sys/mtu"));
    assert!(matches!(s.take(g2), Message::Notify { .. }));
    s.ack_ok(g2, 1);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    // the peer that waits gets no request, and `a` has the node
    let asked = s.asked_to(a, "apply");
    assert_eq!(
        nodes(&asked),
        [("/d:sys/mtu", Some(v("1500")), Some(v("9000")))]
    );
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    s.none(g2);
}

#[test]
fn an_owner_of_one_value_of_a_leaf_list_gets_the_change_of_that_value() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/extra/dns[.=d1]", APPLY, 0);
    s.put(ui, 2, "running", "/extra", "{dns: [d1, d2]}");
    let asked = s.asked_to(a, "apply");
    assert_eq!(nodes(&asked), [("/d:extra/dns[.=d1]", None, Some(v("d1")))]);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    // a change of another value does not go to it
    s.put(ui, 3, "running", "/extra", "{dns: [d3]}");
    s.ack_ok(ui, 3);
    s.none(a);
}

#[test]
fn a_path_that_the_hub_cannot_find_in_a_content_is_refused_for_an_owner() {
    let (mut s, _) = base();
    let (a, _) = s.join("a");
    // an entry of a list inside `anydata`, and an entry by its position
    for (n, path) in [(1, "/extra/blob/l[k=1]"), (2, "/extra/dns[0]")] {
        s.ask(a, Some(n), owner(n, "running", path, APPLY));
        assert_eq!(s.ack_err(a, n), Code::BadValue, "{path}");
    }
    // a member of a mapping inside `anydata` is found
    s.ask(a, Some(3), owner(3, "running", "/extra/blob/x", APPLY));
    s.ack_ok(a, 3);
}

/// `a` applies at `/sys`, and `b` at `/sys/mtu`, which is below it.
fn upper_and_lower(upper: i64, lower: i64) -> (Sim, u64, u64, u64) {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys", APPLY, upper);
    let b = s.taker("b", "/sys/mtu", APPLY, lower);
    (s, ui, a, b)
}

/// The owner `c` gets `apply` and answers `ok`.
#[track_caller]
fn applies(s: &mut Sim, c: u64) -> Asked {
    let asked = s.asked_to(c, "apply");
    s.says(c, &asked, Ok(()));
    asked
}

#[test]
fn each_owner_whose_path_has_the_node_gets_the_change() {
    let (mut s, ui, a, b) = upper_and_lower(0, 0);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    // the upper owner gets the difference of the lower owner too
    let to_a = applies(&mut s, a);
    assert_eq!(
        nodes(&to_a),
        [("/d:sys/mtu", Some(v("1500")), Some(v("9000")))]
    );
    let to_b = applies(&mut s, b);
    assert_eq!(
        nodes(&to_b),
        [("/d:sys/mtu", Some(v("1500")), Some(v("9000")))]
    );
    s.ack_ok(ui, 2);
}

#[test]
fn an_owner_whose_path_has_no_node_that_changes_gets_no_request() {
    let (mut s, ui, a, b) = upper_and_lower(0, 0);
    s.put(ui, 2, "running", "/sys/name", "r2");
    applies(&mut s, a);
    s.ack_ok(ui, 2);
    s.none(b);
}

#[test]
fn the_owners_that_only_remove_get_apply_from_the_lowest_priority() {
    let (mut s, ui, a, b) = upper_and_lower(10, 5);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    // a write: the highest priority first
    applies(&mut s, a);
    applies(&mut s, b);
    s.ack_ok(ui, 2);
    let gone = vec![change(EditKind::Delete, "/sys/mtu", None)];
    s.ask(ui, Some(3), edit("running", gone, false));
    // a removal: the lowest priority first
    s.none(a);
    let to_b = applies(&mut s, b);
    assert_eq!(nodes(&to_b), [("/d:sys/mtu", Some(v("9000")), None)]);
    let to_a = applies(&mut s, a);
    assert_eq!(nodes(&to_a), [("/d:sys/mtu", Some(v("9000")), None)]);
    s.ack_ok(ui, 3);
}

#[test]
fn an_owner_that_writes_and_removes_in_one_change_has_the_order_of_a_write() {
    let (mut s, ui, a, b) = upper_and_lower(5, 8);
    // `a` gets a new name and loses the MTU. `b` only loses the MTU.
    let both = vec![
        merge("/sys/name", "r2"),
        change(EditKind::Delete, "/sys/mtu", None),
    ];
    s.ask(ui, Some(2), edit("running", both, false));
    // the keys are 5 for `a` and -8 for `b`
    s.none(b);
    applies(&mut s, a);
    applies(&mut s, b);
    s.ack_ok(ui, 2);
}

#[test]
fn with_a_priority_below_zero_the_owners_that_remove_are_before_the_owners_that_write() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/sys/name", APPLY, -3);
    let b = s.taker("b", "/sys/mtu", APPLY, -5);
    let both = vec![
        merge("/sys/name", "r2"),
        change(EditKind::Delete, "/sys/mtu", None),
    ];
    s.ask(ui, Some(2), edit("running", both, false));
    // the keys are -3 for `a`, which writes, and 5 for `b`, which removes
    s.none(a);
    applies(&mut s, b);
    applies(&mut s, a);
    s.ack_ok(ui, 2);
}

#[test]
fn owners_that_remove_with_the_same_priority_get_apply_at_the_same_time() {
    let (mut s, ui, a, b) = upper_and_lower(4, 4);
    let gone = vec![change(EditKind::Delete, "/sys/mtu", None)];
    s.ask(ui, Some(2), edit("running", gone, false));
    let to_a = s.asked_to(a, "apply");
    let to_b = s.asked_to(b, "apply");
    s.says(a, &to_a, Ok(()));
    s.says(b, &to_b, Ok(()));
    s.ack_ok(ui, 2);
}

#[test]
fn the_hub_takes_a_removal_back_in_the_opposite_order_of_the_requests() {
    let (mut s, ui) = base();
    let low = s.taker("low", "/sys/mtu", APPLY, 1);
    let mid = s.taker("mid", "/sys/name", APPLY, 2);
    let high = s.taker("high", "/sys", APPLY, 3);
    let gone = vec![
        change(EditKind::Delete, "/sys/mtu", None),
        change(EditKind::Delete, "/sys/name", None),
    ];
    s.ask(ui, Some(2), edit("running", gone, false));
    applies(&mut s, low);
    applies(&mut s, mid);
    let refused = s.asked_to(high, "apply");
    s.says(high, &refused, Err((Code::Denied, "no")));
    // `mid` got the request after `low`, so it takes the change back first
    s.none(low);
    let back = applies(&mut s, mid);
    assert_eq!(nodes(&back), [("/d:sys/name", None, Some(v("r1")))]);
    applies(&mut s, low);
    assert_eq!(s.ack_err(ui, 2), Code::Denied);
}

#[test]
fn without_a_schema_an_empty_mapping_that_goes_away_is_a_removal() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    s.put(ui, 1, "plain", "/a", "{b: {}, c: 1}");
    s.ack_ok(ui, 1);
    let (low, _) = s.join("low");
    let (high, _) = s.join("high");
    for (c, path, priority) in [(low, "/a/b", 1), (high, "/a", 2)] {
        let mut op = owner(1, "plain", path, APPLY);
        if let Operation::Register { priority: p, .. } = &mut op {
            *p = priority;
        }
        s.ask(c, Some(1), op);
        s.ack_ok(c, 1);
    }
    let gone = vec![change(EditKind::Delete, "/a/b", None)];
    s.ask(ui, Some(2), edit("plain", gone, false));
    s.none(high);
    applies(&mut s, low);
    applies(&mut s, high);
    s.ack_ok(ui, 2);
}

#[test]
fn owners_of_different_groups_at_one_path_each_get_the_change() {
    let (mut s, ui) = base();
    let (a, _) = s.join("a");
    let (b, _) = s.join("b");
    s.ask(a, Some(1), grouped(1, "/sys", Some("x")));
    s.ack_ok(a, 1);
    s.ask(b, Some(1), grouped(1, "/sys", Some("y")));
    s.ack_ok(b, 1);
    s.put(ui, 2, "running", "/sys/mtu", "9000");
    let to_a = s.asked_to(a, "apply");
    let to_b = s.asked_to(b, "apply");
    assert_eq!(nodes(&to_a), nodes(&to_b));
    s.says(a, &to_a, Ok(()));
    s.says(b, &to_b, Ok(()));
    s.ack_ok(ui, 2);
}

/// A measurement, not a check: the time of one change of a large datastore with many
/// owners. Run it with `cargo test --release -p ydb --lib -- --ignored --nocapture
/// the_time_of_a_change`.
#[test]
#[ignore = "a measurement"]
fn the_time_of_a_change_of_a_large_datastore() {
    const PORTS: usize = 1_000;
    const OWNERS: usize = 20;
    const CHANGES: u64 = 20;
    // the time is that of the hub, without the comparison of the tests
    super::super::txn::former::OFF.with(|off| off.set(true));
    // one datastore: a datastore that follows `running` adds its own cost to each change
    let mut s = sim_with(|cfg| {
        cfg.txn_timeout_ms = 60_000;
        cfg.datastores.retain(|d| d.name == "running");
    });
    let (ui, _) = s.join("ui");
    let mut ports = String::from("{port: [");
    for n in 0..PORTS {
        ports.push_str(&format!("{{name: p{n}, id: {n}}},"));
    }
    ports.push_str("]}");
    s.put(ui, 2, "running", "/ports", &ports);
    s.ack_ok(ui, 2);
    let mut owners = vec![s.taker("all", "/ports/port[name=*]", APPLY, 0)];
    for n in 1..OWNERS {
        let path = format!("/ports/port[name=p{n}]");
        owners.push(s.taker(&format!("o{n}"), &path, APPLY, 0));
    }
    let start = std::time::Instant::now();
    for n in 0..CHANGES {
        // the entry p1 has two owners, and each other entry has one
        let path = format!("/ports/port[name=p{}]/id", n % 2 + 1);
        s.put(ui, 10 + n, "running", &path, &format!("{}", 90_000 + n));
        for &c in &owners {
            while let Some(m) = s.inbox.get_mut(&c).and_then(|q| q.pop_front()) {
                let Message::Request { id, from, .. } = m else {
                    continue;
                };
                let reply = Reply {
                    id: id.unwrap(),
                    result: Ok(None),
                    detail: None,
                    stale: Vec::new(),
                    version: None,
                    unrefreshed: Vec::new(),
                    metadata: None,
                };
                s.send(c, &Message::Reply { to: from, reply });
            }
        }
        s.ack_ok(ui, 10 + n);
    }
    let each = start.elapsed() / u32::try_from(CHANGES).unwrap();
    println!("{PORTS} ports, {OWNERS} owners: {each:?} for one change");
}

#[test]
fn an_owner_gets_the_path_of_a_member_with_the_name_of_a_pattern() {
    for path in ["/acl", "/acl/*"] {
        let mut s = sim();
        let (ui, _) = s.join("ui");
        s.put(
            ui,
            1,
            "plain",
            "/",
            "{o: 1, acl: {'*': deny, bob: allow, a/b: 1}}",
        );
        s.ack_ok(ui, 1);
        let (a, _) = s.join("a");
        s.ask(a, Some(1), owner(7, "plain", path, APPLY));
        s.ack_owner(a, 1);
        for (id, at, yaml) in [(2, "/acl", "{'*': allow}"), (3, "/acl/\\*", "deny")] {
            let was = if id == 2 { "deny" } else { "allow" };
            let now = if id == 2 { "allow" } else { "deny" };
            s.put(ui, id, "plain", at, yaml);
            let asked = s.asked_to(a, "apply");
            let want = (
                DeltaOp::Modified,
                "/acl/\\*".to_owned(),
                Some(v(was)),
                Some(v(now)),
            );
            assert_eq!(asked.entries(), vec![want], "{path} {at}");
            s.says(a, &asked, Ok(()));
            s.ack_ok(ui, id);
        }
        assert_eq!(s.now_at(ui, "plain", "/acl/\\*"), Some(v("deny")));
        s.put(ui, 4, "plain", "/acl", "{a/b: 2}");
        let asked = s.asked_to(a, "apply");
        let want = (
            DeltaOp::Modified,
            "/acl/a\\/b".to_owned(),
            Some(v("1")),
            Some(v("2")),
        );
        assert_eq!(asked.entries(), vec![want], "{path}");
    }
}

#[test]
fn a_commit_of_an_entry_with_a_control_character_in_its_key_keeps_the_other_data() {
    let (mut s, ui) = base();
    let (e0, odd) = ("{name: e0}", "{name: \"a\\x7Fb\"}");
    s.put(ui, 2, "running", "/ports", &format!("port: [{e0}, {odd}]"));
    s.ack_ok(ui, 2);
    // the candidate loses the entry, then gets it again
    for (id, all) in [(3, format!("[{e0}]")), (5, format!("[{odd}, {e0}]"))] {
        let port = format!("port: {all}");
        let change = change(EditKind::Replace, "/ports", Some(&port));
        s.ask(ui, Some(id), edit("candidate", vec![change], false));
        s.ack_ok(ui, id);
        let commit = Operation::Commit {
            datastore: "candidate".into(),
            timeout_ms: None,
        };
        s.ask(ui, Some(id + 1), commit);
        s.ack_ok(ui, id + 1);
        assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
        assert_eq!(s.now_at(ui, "running", "/ports/port"), Some(v(&all)));
    }
}

#[test]
fn a_pattern_matches_an_entry_with_a_control_character_in_its_key() {
    let (mut s, ui) = base();
    let a = s.taker("a", "/ports/port[name=*]", APPLY, 0);
    let odd = "{name: \"a\\x7Fb\"}";
    s.put(ui, 2, "running", "/ports", &format!("port: [{odd}]"));
    let asked = s.asked_to(a, "apply");
    let path = "/d:ports/port[name=\"a\\u007fb\"]".to_owned();
    let want = (DeltaOp::Created, path.clone(), None, Some(v(odd)));
    assert_eq!(asked.entries(), [want]);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    assert_eq!(s.now_at(ui, "running", &path), Some(v(odd)));
}

#[test]
fn an_edit_with_a_name_that_no_path_can_have_is_refused() {
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let before = "{acl: {x: 1}}";
    s.put(ui, 1, "plain", "/", before);
    s.ack_ok(ui, 1);
    let mut id = 1;
    for kind in [EditKind::Merge, EditKind::Replace, EditKind::Create] {
        for value in [
            "{'': 1}",
            "{'bob ': 1}",
            "{\"a\\tb\": 1}",
            "{in: {'': 1}}",
            "[{'': 1}]",
        ] {
            id += 1;
            let good = change(EditKind::Merge, "/acl/x", Some("2"));
            let list = vec![good, change(kind, "/new", Some(value))];
            s.ask(ui, Some(id), edit("plain", list, false));
            assert_eq!(s.ack_err(ui, id), Code::BadValue, "{kind:?} {value}");
        }
    }
    // an entry of a list with a tag
    id += 1;
    let mut tagged = change(EditKind::Merge, "/new", None);
    let entries = Box::new(v("[{k: 1, '': 1}]"));
    tagged.payload = Some(Value::Tagged("!ydb!list:k".into(), entries));
    s.ask(ui, Some(id), edit("plain", vec![tagged], false));
    assert_eq!(s.ack_err(ui, id), Code::BadValue);
    for path in ["/acl/bob ", "/bob /x", "/acl/", "//x"] {
        id += 1;
        s.put(ui, id, "plain", path, "1");
        assert_eq!(s.ack_err(ui, id), Code::BadValue, "`{path}`");
    }
    assert_eq!(s.now_at(ui, "plain", "/"), Some(v(before)));
    // a path can have each other name
    let odd = "{acl: {' a b': 1, '*': 1, '[k=1]': 1, a/b: 1, x: 1, 'x=y': 1}}";
    s.put(ui, 100, "plain", "/", odd);
    s.ack_ok(ui, 100);
    assert_eq!(s.now_at(ui, "plain", "/"), Some(v(odd)));
}

#[test]
fn a_key_value_in_a_list_that_is_a_mapping_can_have_each_character() {
    let (mut s, ui) = base();
    let want = v("[{id: 1, name: 'e0 '}]");
    s.put(ui, 2, "running", "/ports", "port: {'e0 ': {id: 1}}");
    s.ack_ok(ui, 2);
    assert_eq!(s.now_at(ui, "running", "/ports/port"), Some(want.clone()));
    // without a schema, the tag tells the list: in the value, or in the datastore
    let tagged = |inner: &str| Value::Tagged("!ydb!list:name".into(), Box::new(v(inner)));
    let mut first = change(EditKind::Merge, "/port", None);
    first.payload = Some(tagged("{'e0 ': {id: 2}}"));
    let next = change(EditKind::Merge, "/", Some("port: {'e0 ': {id: 1}}"));
    s.ask(ui, Some(3), edit("plain", vec![first, next], false));
    s.ack_ok(ui, 3);
    let at = "/port[name=\"e0 \"]/id";
    assert_eq!(s.now_at(ui, "plain", at), Some(v("1")));
    // the members of an entry are names
    for (id, datastore, path) in [(4, "plain", "/"), (5, "plain", "/port")] {
        let entry = "{'e1': {'': 1}}";
        let value = if path == "/" {
            format!("port: {entry}")
        } else {
            entry.into()
        };
        s.put(ui, id, datastore, path, &value);
        assert_eq!(s.ack_err(ui, id), Code::BadValue, "{path}");
    }
}

#[test]
fn a_list_can_have_a_key_with_a_dot_in_its_name_and_no_key_that_no_path_can_have() {
    let list = |key: &str, inner: &str| {
        let mut e = change(EditKind::Merge, "/acl", None);
        e.payload = Some(Value::Tagged(
            format!("!ydb!list:{key}"),
            Box::new(v(inner)),
        ));
        e
    };
    let mut s = sim();
    let (ui, _) = s.join("ui");
    let entries = "[{vlan.id: 1, x: 1}, {vlan.id: 2}]";
    s.ask(
        ui,
        Some(1),
        edit("plain", vec![list("vlan.id", entries)], false),
    );
    s.ack_ok(ui, 1);
    let (a, _) = s.join("a");
    s.ask(a, Some(1), owner(7, "plain", "/acl", APPLY));
    s.ack_owner(a, 1);
    s.ask(
        ui,
        Some(2),
        edit(
            "plain",
            vec![change(EditKind::Delete, "/acl[vlan.id=2]", None)],
            false,
        ),
    );
    let asked = s.asked_to(a, "apply");
    let paths: Vec<String> = asked.entries().into_iter().map(|e| e.1).collect();
    assert_eq!(paths, ["/acl[vlan.id=2]"]);
    s.says(a, &asked, Ok(()));
    s.ack_ok(ui, 2);
    assert_eq!(
        s.now_at(ui, "plain", "/acl"),
        Some(v("[{vlan.id: 1, x: 1}]"))
    );
    for (id, key) in [(3, "1"), (4, "."), (5, "k;1"), (6, "a=b")] {
        let mut e = list(key, "[]");
        e.path = "/other".into();
        s.ask(ui, Some(id), edit("plain", vec![e], false));
        assert_eq!(s.ack_err(ui, id), Code::BadValue, "`{key}`");
    }
}
