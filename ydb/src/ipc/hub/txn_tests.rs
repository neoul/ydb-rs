//! The owners of a path examine and apply a change before the datastore has it
//! (docs/apply-plan.md).

use super::*;
use crate::ipc::op::{Handle, LostMark, Role as RegRole};

const MODULE: &str = "module d { yang-version 1.1; namespace urn:d; prefix d;
  container sys {
    leaf name { type string; }
    leaf mtu { type uint16; }
  }
  container ports {
    list port {
      key name;
      leaf name { type string; }
      leaf id { type uint32; }
    }
  }
}";

fn datastore(name: &str, permission: &str, schema: Option<&str>) -> Datastore {
    Datastore {
        name: name.into(),
        write_permission: permission.into(),
        schema: schema.map(str::to_owned),
        content: "all".into(),
        config_from: None,
        message_defaults: "keep".into(),
        commit_to: None,
    }
}

/// A hub with `running` (each peer writes it, with a schema), `plain` (each peer writes it,
/// without a schema) and `main` (only the owner writes it).
fn sim_with(change: impl FnOnce(&mut HubConfig)) -> Sim {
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
    let mut cfg = HubConfig {
        datastores: vec![
            datastore("running", "any", Some("d")),
            datastore("plain", "any", None),
            datastore("main", "owner", None),
        ],
        preempt_grace_ms: 0,
        ..HubConfig::default()
    };
    change(&mut cfg);
    let mut s = Sim::with(HubConfig::default());
    s.hub = Hub::with_schemas(cfg, &schemas).unwrap();
    s
}

fn sim() -> Sim {
    sim_with(|_| {})
}

/// An owner registration of `path` in `datastore` with `handles`.
fn owner(reg: u64, datastore: &str, path: &str, handles: &[Handle]) -> Operation {
    Operation::Register {
        reg,
        datastore: datastore.into(),
        path: path.into(),
        roles: vec![RegRole::Owner],
        handles: handles.to_vec(),
        priority: 0,
        on_lost: vec![],
        preempt: true,
        restore: false,
        refresh_ms: None,
        initial: true,
        tags: true,
        schema: None,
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
    let (a, _) = s.provider("a");
    let (ui, _) = s.consumer("ui");
    for (n, handles) in [
        (1, vec![Handle::Apply]),
        (2, vec![Handle::Check, Handle::Apply]),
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
    // an owner does not keep another peer from a write
    s.ask(
        ui,
        Some(9),
        edit(
            "running",
            vec![merge("/ports/port[name=p4]/id", "4")],
            false,
        ),
    );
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
    let (a, _) = s.provider("a");
    let with = |mut op: Operation, change: &dyn Fn(&mut Operation)| {
        change(&mut op);
        op
    };
    let apply = || owner(1, "running", "/sys", &[Handle::Apply]);
    let bad = [
        // `check` and `apply` are for a datastore that each peer writes, with a schema
        owner(1, "main", "/sys", &[Handle::Apply]),
        owner(1, "main", "/sys", &[Handle::Check]),
        owner(1, "plain", "/sys", &[Handle::Apply]),
        owner(1, "plain", "/sys", &[Handle::Check]),
        // the fields for state
        owner(1, "running", "/sys", &[Handle::Refresh]),
        with(apply(), &|op| {
            if let Operation::Register { refresh_ms, .. } = op {
                *refresh_ms = Some(100);
            }
        }),
        with(apply(), &|op| {
            if let Operation::Register { on_lost, .. } = op {
                *on_lost = vec![LostMark::Keep];
            }
        }),
        with(apply(), &|op| {
            if let Operation::Register { preempt, .. } = op {
                *preempt = false;
            }
        }),
        with(apply(), &|op| {
            if let Operation::Register { restore, .. } = op {
                *restore = true;
            }
        }),
        // not built (docs/register-design.md)
        with(apply(), &|op| {
            if let Operation::Register { on_lost, .. } = op {
                *on_lost = vec![LostMark::Refuse];
            }
        }),
        // a path that the schema does not have
        owner(1, "running", "/nothing", &[Handle::Apply]),
    ];
    for op in bad {
        let text = format!("{op:?}");
        s.ask(a, Some(8), op);
        assert_eq!(s.ack_err(a, 8), Code::BadValue, "{text}");
        s.none(a);
    }
    s.ask(a, Some(1), apply());
    s.ack_ok(a, 1);
}

#[test]
fn an_owner_that_leaves_a_datastore_that_each_peer_writes_marks_no_data() {
    let mut s = sim();
    let (a, _) = s.provider("a");
    let (ui, _) = s.consumer("ui");
    s.ask(a, Some(1), owner(1, "running", "/sys", &[Handle::Call]));
    s.ack_ok(a, 1);
    s.ask(
        ui,
        Some(2),
        edit("running", vec![merge("/sys/mtu", "1500")], false),
    );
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
    let (ui, _) = s.consumer("ui");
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
    // a datastore that only the owner writes has no such time
    let (a, _) = s.provider("a");
    s.ask(a, Some(1), owner(1, "main", "/x", &[]));
    s.ack_ok(a, 1);
    let mut op = edit("main", vec![merge("/x", "1")], false);
    if let Operation::Edit { timeout_ms, .. } = &mut op {
        *timeout_ms = Some(0);
    }
    s.ask(a, Some(2), op);
    s.ack_ok(a, 2);
}
