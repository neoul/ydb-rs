//! `Yangdb::apply`: the edit operations of NETCONF `<edit-config>` and gNMI `Set`
//! (docs/yangdb-apply-design.md).

use ydb::{Edit, Error, Op, SchemaSet, Store, Yangdb};

const YANG: &str = "module sys { yang-version 1.1; namespace \"urn:s\"; prefix s;
  container system {
    leaf hostname { type string; mandatory true; }
    leaf mtu { type uint16; }
    leaf mode { type string; default \"auto\"; }
    list user { key name; leaf name { type string; } leaf uid { type uint8; } }
  }
  container other { leaf x { type string; } }
}";

fn ds(tag: &str) -> Yangdb {
    let tag = tag.to_owned();
    let mut d = Yangdb::new(move || {
        let dir = std::env::temp_dir().join(format!("ydb-apply-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sys.yang"), YANG).unwrap();
        let mut s = SchemaSet::new();
        s.load_file(dir.join("sys.yang")).unwrap();
        s
    });
    d.edit(
        "a",
        Store::Running,
        "/",
        "system:\n  hostname: r1\n  mtu: 1500\n  user:\n    - {name: ann, uid: 1}\n    - {name: bob, uid: 2}\n",
    )
    .unwrap();
    d
}

fn get(d: &mut Yangdb, p: &str) -> Option<String> {
    d.get(Store::Running, p)
}

#[test]
fn merge_adds_data_and_keeps_the_rest() {
    let mut d = ds("merge");
    let ch = d
        .apply(
            "a",
            Store::Running,
            &[
                Edit::merge("/system", "mtu: 9000\n"),
                Edit::merge("/other", "x: y\n"),
            ],
        )
        .unwrap();
    assert!(ch.iter().any(|c| c.op == Op::Replace), "{ch:?}");
    assert_eq!(get(&mut d, "/system/mtu").as_deref(), Some("9000"));
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r1"));
    assert_eq!(get(&mut d, "/other/x").as_deref(), Some("y"));
}

#[test]
fn a_failing_edit_undoes_the_edits_before_it() {
    let mut d = ds("rollback");
    let e = d
        .apply(
            "a",
            Store::Running,
            &[
                Edit::merge("/system", "mtu: 9000\n"),
                Edit::merge("/system", "mtu: 70000\n"),
            ],
        )
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::InvalidValue(_)),
        "{e}"
    );
    assert_eq!(get(&mut d, "/system/mtu").as_deref(), Some("1500"));
}

#[test]
fn replace_swaps_a_node_and_drops_what_the_request_does_not_give() {
    let mut d = ds("replace");
    // the entry `ann` loses its `uid`; the entry `bob` stays
    d.apply(
        "a",
        Store::Running,
        &[Edit::replace("/system/user[name=ann]", "name: ann\n")],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/user[name=ann]/uid"), None);
    assert_eq!(
        get(&mut d, "/system/user[name=bob]/uid").as_deref(),
        Some("2")
    );
    // replace creates the node when it does not exist
    d.apply(
        "a",
        Store::Running,
        &[Edit::replace(
            "/system/user[name=eve]",
            "name: eve\nuid: 9\n",
        )],
    )
    .unwrap();
    assert_eq!(
        get(&mut d, "/system/user[name=eve]/uid").as_deref(),
        Some("9")
    );
}

#[test]
fn replace_of_a_leaf_with_a_default_reads_the_default_after_the_leaf_is_dropped() {
    let mut d = ds("default");
    d.apply(
        "a",
        Store::Running,
        &[Edit::merge("/system", "mode: manual\n")],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/mode").as_deref(), Some("manual"));
    d.apply(
        "a",
        Store::Running,
        &[Edit::replace("/system", "hostname: r1\n")],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/mtu"), None);
    assert_eq!(get(&mut d, "/system/mode").as_deref(), Some("auto"));
}

#[test]
fn replace_with_a_bad_value_keeps_the_old_node() {
    let mut d = ds("replace-bad");
    let e = d
        .apply(
            "a",
            Store::Running,
            &[Edit::replace(
                "/system/user[name=ann]",
                "name: ann\nuid: 300\n",
            )],
        )
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::InvalidValue(_)),
        "{e}"
    );
    assert_eq!(
        get(&mut d, "/system/user[name=ann]/uid").as_deref(),
        Some("1")
    );
}

#[test]
fn replace_at_the_root_replaces_the_whole_store() {
    let mut d = ds("root");
    d.apply(
        "a",
        Store::Running,
        &[Edit::replace("/", "system:\n  hostname: r2\n")],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r2"));
    assert_eq!(get(&mut d, "/system/mtu"), None);
    assert_eq!(get(&mut d, "/system/user[name=ann]/uid"), None);
}

#[test]
fn create_adds_a_missing_node_and_refuses_an_existing_one() {
    let mut d = ds("create");
    d.apply(
        "a",
        Store::Running,
        &[Edit::create(
            "/system/user[name=eve]",
            "name: eve\nuid: 9\n",
        )],
    )
    .unwrap();
    assert_eq!(
        get(&mut d, "/system/user[name=eve]/uid").as_deref(),
        Some("9")
    );
    let e = d
        .apply(
            "a",
            Store::Running,
            &[
                Edit::merge("/system", "mtu: 1400\n"),
                Edit::create("/system/user[name=ann]", "name: ann\n"),
            ],
        )
        .unwrap_err();
    assert!(matches!(e, Error::DataExists(_)), "{e}");
    assert_eq!(e.error_tag(), Some("data-exists"));
    assert_eq!(
        get(&mut d, "/system/mtu").as_deref(),
        Some("1500"),
        "all or nothing"
    );
}

#[test]
fn delete_removes_a_node_and_refuses_a_missing_one() {
    let mut d = ds("delete");
    d.apply(
        "a",
        Store::Running,
        &[Edit::delete("/system/user[name=ann]")],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/user[name=ann]/uid"), None);
    let e = d
        .apply(
            "a",
            Store::Running,
            &[Edit::delete("/system/user[name=ann]")],
        )
        .unwrap_err();
    assert!(matches!(e, Error::DataMissing(_)), "{e}");
    assert_eq!(e.error_tag(), Some("data-missing"));
}

#[test]
fn remove_removes_a_node_and_ignores_a_missing_one() {
    let mut d = ds("remove");
    d.apply(
        "a",
        Store::Running,
        &[
            Edit::remove("/system/user[name=ann]"),
            Edit::remove("/system/user[name=ann]"),
            Edit::remove("/other/x"),
        ],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/user[name=ann]/uid"), None);
    assert_eq!(
        get(&mut d, "/system/user[name=bob]/uid").as_deref(),
        Some("2")
    );
}

#[test]
fn none_checks_that_a_node_exists_and_changes_nothing() {
    let mut d = ds("none");
    let ch = d
        .apply("a", Store::Running, &[Edit::none("/system/user[name=ann]")])
        .unwrap();
    assert!(ch.is_empty());
    let e = d
        .apply("a", Store::Running, &[Edit::none("/system/user[name=zed]")])
        .unwrap_err();
    assert!(matches!(e, Error::DataMissing(_)), "{e}");
}

#[test]
fn the_edits_run_in_order() {
    let mut d = ds("order");
    // gNMI order: delete, replace, update
    d.apply(
        "a",
        Store::Running,
        &[
            Edit::remove("/system/user[name=bob]"),
            Edit::replace("/system/user[name=ann]", "name: ann\nuid: 5\n"),
            Edit::merge("/system/user[name=ann]", "uid: 6\n"),
        ],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/user[name=bob]/uid"), None);
    assert_eq!(
        get(&mut d, "/system/user[name=ann]/uid").as_deref(),
        Some("6")
    );
    // a delete before a create of the same node is fine
    d.apply(
        "a",
        Store::Running,
        &[
            Edit::delete("/system/user[name=ann]"),
            Edit::create("/system/user[name=ann]", "name: ann\nuid: 7\n"),
        ],
    )
    .unwrap();
    assert_eq!(
        get(&mut d, "/system/user[name=ann]/uid").as_deref(),
        Some("7")
    );
}

#[test]
fn a_value_that_does_not_fit_the_operation_is_an_invalid_value() {
    let mut d = ds("args");
    for bad in [
        Edit {
            yaml: None,
            ..Edit::merge("/system", "")
        },
        Edit {
            yaml: Some("x: 1\n".into()),
            ..Edit::delete("/other")
        },
        Edit {
            yaml: Some("x: 1\n".into()),
            ..Edit::none("/other")
        },
    ] {
        let e = d.apply("a", Store::Running, &[bad]).unwrap_err();
        assert!(matches!(e, Error::InvalidValue(_)), "{e}");
        assert_eq!(e.error_tag(), Some("invalid-value"));
    }
}

#[test]
fn another_sessions_lock_refuses_the_request() {
    let mut d = ds("lock");
    d.lock("b", Store::Running).unwrap();
    let e = d
        .apply("a", Store::Running, &[Edit::merge("/other", "x: y\n")])
        .unwrap_err();
    assert!(matches!(e, Error::InUse(_)), "{e}");
    // the lock owner can write
    d.apply("b", Store::Running, &[Edit::merge("/other", "x: y\n")])
        .unwrap();
}

#[test]
fn candidate_may_be_incomplete_until_commit() {
    let mut d = ds("candidate");
    d.copy("a", Store::Running, Store::Candidate).unwrap();
    // `hostname` is mandatory; the candidate store accepts the gap
    d.apply("a", Store::Candidate, &[Edit::delete("/system/hostname")])
        .unwrap();
    let e = d.commit("a").unwrap_err();
    assert!(
        matches!(e, Error::Validation(_)),
        "the commit validates: {e}"
    );
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r1"));
}

#[test]
fn running_refuses_an_edit_that_breaks_a_constraint() {
    let mut d = ds("running-invalid");
    let e = d
        .apply("a", Store::Running, &[Edit::delete("/system/hostname")])
        .unwrap_err();
    assert!(matches!(e, Error::Validation(_)), "{e}");
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r1"));
}

#[test]
fn union_replace_is_remove_of_the_root_then_merges_in_one_transaction() {
    let mut d = ds("union");
    d.apply(
        "a",
        Store::Running,
        &[
            Edit::remove("/"),
            Edit::merge("/system", "hostname: r9\n"),
            Edit::merge("/other", "x: y\n"),
        ],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r9"));
    assert_eq!(get(&mut d, "/system/mtu"), None, "the old data is gone");
    assert_eq!(get(&mut d, "/other/x").as_deref(), Some("y"));
    // a failing step keeps the old configuration
    let e = d
        .apply(
            "a",
            Store::Running,
            &[Edit::remove("/"), Edit::merge("/system", "mtu: 70000\n")],
        )
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::InvalidValue(_)),
        "{e}"
    );
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r9"));
}
