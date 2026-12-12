//! `Yangdb::apply`: the edit operations of NETCONF `<edit-config>` and gNMI `Set`
//! (docs/yangdb-apply-design.md).

use ydb::{Edit, Error, Insert, Op, SchemaSet, Store, Yangdb};

const YANG: &str = "module sys { yang-version 1.1; namespace \"urn:s\"; prefix s;
  container system {
    leaf hostname { type string; mandatory true; }
    leaf mtu { type uint16; }
    leaf mode { type string; default \"auto\"; }
    list user { key name; leaf name { type string; } leaf uid { type uint8; } }
  }
  container other { leaf x { type string; } }
  container net {
    list route { key \"dst via\"; leaf dst { type string; } leaf via { type string; } leaf metric { type uint8; } }
  }
  container fw {
    list rule { key name; ordered-by user; leaf name { type string; } leaf act { type string; } }
    leaf-list cipher { type string; ordered-by user; }
  }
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
    d.edit(
        "a",
        Store::Running,
        "/fw",
        "rule:\n  - {name: a, act: x}\n  - {name: b, act: x}\n  - {name: c, act: x}\ncipher: [x, y, z]\n",
    )
    .unwrap();
    d.edit(
        "a",
        Store::Running,
        "/net",
        "route:\n  - {dst: \"10\", via: a, metric: 1}\n  - {dst: \"10\", via: b, metric: 2}\n  - {dst: \"20\", via: a, metric: 3}\n",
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
        matches!(
            e,
            Error::Validation(_) | Error::Constraint(_) | Error::InvalidValue(_)
        ),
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
        matches!(
            e,
            Error::Validation(_) | Error::Constraint(_) | Error::InvalidValue(_)
        ),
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
        matches!(e, Error::Validation(_) | Error::Constraint(_)),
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
    assert!(
        matches!(e, Error::Validation(_) | Error::Constraint(_)),
        "{e}"
    );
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
        matches!(
            e,
            Error::Validation(_) | Error::Constraint(_) | Error::InvalidValue(_)
        ),
        "{e}"
    );
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r9"));
}

fn order(d: &mut Yangdb, path: &str) -> String {
    let n = d.root(Store::Running).at(path).unwrap();
    n.children()
        .map(|(_, c)| {
            c.as_str()
                .map(str::to_owned)
                .or_else(|| c.get("name").and_then(|x| x.as_str()).map(str::to_owned))
                .unwrap()
        })
        .collect::<Vec<_>>()
        .join("")
}

fn ins(path: &str, yaml: &str, at: Insert) -> Edit {
    Edit::merge(path, yaml).with_insert(at)
}

#[test]
fn insert_places_a_list_entry_first_last_before_or_after() {
    let mut d = ds("ins-list");
    assert_eq!(order(&mut d, "/fw/rule"), "abc");
    let run = |d: &mut Yangdb, e: Edit| d.apply("a", Store::Running, &[e]).unwrap();
    run(
        &mut d,
        ins("/fw/rule[name=n1]", "name: n1\n", Insert::First),
    );
    assert_eq!(order(&mut d, "/fw/rule"), "n1abc");
    run(&mut d, ins("/fw/rule[name=n2]", "name: n2\n", Insert::Last));
    assert_eq!(order(&mut d, "/fw/rule"), "n1abcn2");
    run(
        &mut d,
        ins(
            "/fw/rule[name=n3]",
            "name: n3\n",
            Insert::Before("[name=b]".into()),
        ),
    );
    assert_eq!(order(&mut d, "/fw/rule"), "n1an3bcn2");
    run(
        &mut d,
        ins(
            "/fw/rule[name=n4]",
            "name: n4\n",
            Insert::After("[name=b]".into()),
        ),
    );
    assert_eq!(order(&mut d, "/fw/rule"), "n1an3bn4cn2");
}

#[test]
fn insert_moves_an_existing_entry_and_without_insert_the_entry_stays() {
    let mut d = ds("ins-move");
    let run = |d: &mut Yangdb, e: Edit| d.apply("a", Store::Running, &[e]).unwrap();
    run(&mut d, ins("/fw/rule[name=c]", "act: y\n", Insert::First));
    assert_eq!(order(&mut d, "/fw/rule"), "cab");
    assert_eq!(get(&mut d, "/fw/rule[name=c]/act").as_deref(), Some("y"));
    // merge and replace without `insert` do not move the entry
    run(&mut d, Edit::merge("/fw/rule[name=a]", "act: m\n"));
    assert_eq!(order(&mut d, "/fw/rule"), "cab");
    run(
        &mut d,
        Edit::replace("/fw/rule[name=a]", "name: a\nact: r\n"),
    );
    assert_eq!(order(&mut d, "/fw/rule"), "cab");
    assert_eq!(get(&mut d, "/fw/rule[name=a]/act").as_deref(), Some("r"));
    // replace with `insert` moves it
    run(
        &mut d,
        Edit::replace("/fw/rule[name=a]", "name: a\n").with_insert(Insert::Last),
    );
    assert_eq!(order(&mut d, "/fw/rule"), "cba");
}

#[test]
fn create_without_insert_puts_the_entry_last() {
    let mut d = ds("ins-create");
    d.apply(
        "a",
        Store::Running,
        &[Edit::create("/fw/rule[name=n]", "name: n\n")],
    )
    .unwrap();
    assert_eq!(order(&mut d, "/fw/rule"), "abcn");
}

#[test]
fn insert_before_a_missing_entry_is_a_bad_attribute() {
    let mut d = ds("ins-missing");
    for at in [
        Insert::Before("[name=zz]".into()),
        Insert::After("[name=zz]".into()),
        Insert::Before("[name=n]".into()), // the entry itself
        Insert::Before("name=a".into()),   // not key predicates
    ] {
        let e = d
            .apply(
                "a",
                Store::Running,
                &[ins("/fw/rule[name=n]", "name: n\n", at)],
            )
            .unwrap_err();
        assert!(matches!(e, Error::BadAttribute(_)), "{e}");
        assert_eq!(e.error_tag(), Some("bad-attribute"));
        assert_eq!(e.error_app_tag(), Some("missing-instance"));
    }
    assert_eq!(order(&mut d, "/fw/rule"), "abc", "nothing changed");
}

#[test]
fn insert_on_a_node_that_is_not_ordered_by_user_is_an_unknown_attribute() {
    let mut d = ds("ins-unordered");
    for e in [
        ins("/system/user[name=zed]", "name: zed\n", Insert::First),
        ins("/system", "mtu: 1\n", Insert::Last),
        ins("/", "other: {x: y}\n", Insert::Last),
    ] {
        let err = d.apply("a", Store::Running, &[e]).unwrap_err();
        assert!(matches!(err, Error::UnknownAttribute(_)), "{err}");
        assert_eq!(err.error_tag(), Some("unknown-attribute"));
    }
}

#[test]
fn insert_with_delete_remove_or_none_is_an_invalid_value() {
    let mut d = ds("ins-args");
    for e in [
        Edit::delete("/fw/rule[name=a]").with_insert(Insert::First),
        Edit::remove("/fw/rule[name=a]").with_insert(Insert::First),
        Edit::none("/fw/rule[name=a]").with_insert(Insert::First),
    ] {
        let err = d.apply("a", Store::Running, &[e]).unwrap_err();
        assert!(matches!(err, Error::InvalidValue(_)), "{err}");
    }
}

#[test]
fn insert_places_the_values_of_a_leaf_list() {
    let mut d = ds("ins-leaf-list");
    let run = |d: &mut Yangdb, e: Edit| d.apply("a", Store::Running, &[e]).unwrap();
    assert_eq!(order(&mut d, "/fw/cipher"), "xyz");
    run(&mut d, ins("/fw/cipher", "[n1]", Insert::First));
    assert_eq!(order(&mut d, "/fw/cipher"), "n1xyz");
    run(&mut d, ins("/fw/cipher", "[n2]", Insert::After("y".into())));
    assert_eq!(order(&mut d, "/fw/cipher"), "n1xyn2z");
    run(&mut d, ins("/fw/cipher", "[z]", Insert::Before("x".into())));
    assert_eq!(order(&mut d, "/fw/cipher"), "n1zxyn2");
    // several values: one at a time, in the order of the request
    run(&mut d, ins("/fw/cipher", "[p, q]", Insert::Last));
    assert_eq!(order(&mut d, "/fw/cipher"), "n1zxyn2pq");
    let e = d
        .apply(
            "a",
            Store::Running,
            &[ins("/fw/cipher", "[w]", Insert::After("nope".into()))],
        )
        .unwrap_err();
    assert!(matches!(e, Error::BadAttribute(_)), "{e}");
    assert_eq!(order(&mut d, "/fw/cipher"), "n1zxyn2pq");
}

#[test]
fn a_failed_insert_in_a_request_undoes_the_edits_before_it() {
    let mut d = ds("ins-rollback");
    let e = d
        .apply(
            "a",
            Store::Running,
            &[
                ins("/fw/rule[name=n]", "name: n\n", Insert::First),
                ins(
                    "/fw/rule[name=m]",
                    "name: m\n",
                    Insert::After("[name=zz]".into()),
                ),
            ],
        )
        .unwrap_err();
    assert!(matches!(e, Error::BadAttribute(_)), "{e}");
    assert_eq!(order(&mut d, "/fw/rule"), "abc");
}

#[test]
fn remove_and_delete_expand_a_wildcard_in_the_path() {
    let mut d = ds("wild");
    d.apply("a", Store::Running, &[Edit::remove("/system/user[name=*]")])
        .unwrap();
    assert_eq!(get(&mut d, "/system/user[name=ann]/uid"), None);
    assert_eq!(get(&mut d, "/system/user[name=bob]/uid"), None);
    assert_eq!(
        get(&mut d, "/system/mtu").as_deref(),
        Some("1500"),
        "the rest stays"
    );
    // nothing matches now: `remove` is silent, `delete` gives `data-missing`
    d.apply("a", Store::Running, &[Edit::remove("/system/user[name=*]")])
        .unwrap();
    let e = d
        .apply("a", Store::Running, &[Edit::delete("/system/user[name=*]")])
        .unwrap_err();
    assert!(matches!(e, Error::DataMissing(_)), "{e}");
}

#[test]
fn a_wildcard_for_one_node_name_deletes_every_child_that_matches() {
    let mut d = ds("wild-name");
    d.apply("a", Store::Running, &[Edit::remove("/fw/*")])
        .unwrap();
    assert!(d.root(Store::Running).at("/fw/rule").is_none());
    assert!(d.root(Store::Running).at("/fw/cipher").is_none());
    assert_eq!(
        get(&mut d, "/system/mtu").as_deref(),
        Some("1500"),
        "other containers stay"
    );
}

#[test]
fn replace_of_a_whole_list_takes_the_order_of_the_request() {
    let mut d = ds("replace-list");
    d.apply(
        "a",
        Store::Running,
        &[Edit::replace(
            "/fw/rule",
            "- {name: c, act: z}\n- {name: a}\n- {name: n}\n",
        )],
    )
    .unwrap();
    assert_eq!(
        order(&mut d, "/fw/rule"),
        "can",
        "`b` is gone, the order is the request's"
    );
    assert_eq!(get(&mut d, "/fw/rule[name=c]/act").as_deref(), Some("z"));
    assert_eq!(
        get(&mut d, "/fw/rule[name=a]/act"),
        None,
        "`act` of `a` is gone"
    );
}

#[test]
fn replace_of_a_whole_leaf_list_takes_the_order_of_the_request() {
    let mut d = ds("replace-leaf-list");
    d.apply(
        "a",
        Store::Running,
        &[Edit::replace("/fw/cipher", "[z, n, x]\n")],
    )
    .unwrap();
    assert_eq!(order(&mut d, "/fw/cipher"), "znx", "`y` is gone");
}

#[test]
fn replace_of_a_whole_list_with_a_bad_entry_keeps_the_old_list() {
    let mut d = ds("replace-list-bad");
    let e = d
        .apply(
            "a",
            Store::Running,
            &[Edit::replace("/fw/rule", "- {name: n}\n- {act: no-key}\n")],
        )
        .unwrap_err();
    assert!(
        matches!(
            e,
            Error::Validation(_) | Error::Constraint(_) | Error::InvalidValue(_)
        ),
        "{e}"
    );
    assert_eq!(order(&mut d, "/fw/rule"), "abc");
}

#[test]
fn a_lock_on_the_part_before_a_wildcard_refuses_the_delete() {
    let mut d = ds("wild-lock");
    d.lock_subtree("b", Store::Running, "/system", None)
        .unwrap();
    let e = d
        .apply("a", Store::Running, &[Edit::remove("/system/user[name=*]")])
        .unwrap_err();
    assert!(matches!(e, Error::InUse(_)), "{e}");
    assert_eq!(
        get(&mut d, "/system/user[name=ann]/uid").as_deref(),
        Some("1")
    );
    // a wildcard path elsewhere is free
    d.apply("a", Store::Running, &[Edit::remove("/fw/rule[name=*]")])
        .unwrap();
}

fn routes(d: &mut Yangdb) -> String {
    d.root(Store::Running)
        .at("/net/route")
        .map(|n| {
            n.children()
                .map(|(_, c)| {
                    format!(
                        "{}{}",
                        c.get("dst").and_then(|x| x.as_str()).unwrap(),
                        c.get("via").and_then(|x| x.as_str()).unwrap()
                    )
                })
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}

#[test]
fn delete_with_a_subset_of_the_keys_removes_every_entry_that_matches() {
    let mut d = ds("keys-subset");
    assert_eq!(routes(&mut d), "10a,10b,20a");
    d.apply("a", Store::Running, &[Edit::delete("/net/route[dst=10]")])
        .unwrap();
    assert_eq!(routes(&mut d), "20a", "both entries with dst 10 are gone");
    let e = d
        .apply("a", Store::Running, &[Edit::delete("/net/route[dst=10]")])
        .unwrap_err();
    assert!(matches!(e, Error::DataMissing(_)), "{e}");
}

#[test]
fn delete_with_all_the_keys_removes_one_entry_and_a_key_with_a_wildcard_value_matches_any() {
    let mut d = ds("keys-all");
    d.apply(
        "a",
        Store::Running,
        &[Edit::delete("/net/route[dst=10][via=b]")],
    )
    .unwrap();
    assert_eq!(routes(&mut d), "10a,20a");
    d.apply("a", Store::Running, &[Edit::remove("/net/route[via=a]")])
        .unwrap();
    assert_eq!(
        routes(&mut d),
        "",
        "`via=a` matches the first key as any value"
    );
}

#[test]
fn a_write_with_a_subset_of_the_keys_is_refused_and_changes_nothing() {
    // gNMI §3.4.5: a path with a subset of the keys is an error for `replace` and `update`
    let mut d = ds("keys-write");
    for e in [
        Edit::merge("/net/route[dst=10]", "metric: 9\n"),
        Edit::replace("/net/route[dst=10]", "metric: 9\n"),
        Edit::create("/net/route[dst=30]", "metric: 9\n"),
    ] {
        let err = d.apply("a", Store::Running, &[e]).unwrap_err();
        assert!(matches!(err, Error::PathMismatch(_)), "{err}");
    }
    assert_eq!(routes(&mut d), "10a,10b,20a");
    assert_eq!(
        get(&mut d, "/net/route[dst=10][via=a]/metric").as_deref(),
        Some("1")
    );
}

#[test]
fn a_write_with_all_the_keys_creates_and_updates_one_entry() {
    let mut d = ds("keys-full");
    d.apply(
        "a",
        Store::Running,
        &[
            Edit::merge("/net/route[dst=\"10\"][via=a]", "metric: 7\n"),
            Edit::create("/net/route[dst=\"30\"][via=c]", "metric: 4\n"),
        ],
    )
    .unwrap();
    assert_eq!(
        get(&mut d, "/net/route[dst=10][via=a]/metric").as_deref(),
        Some("7")
    );
    assert_eq!(
        get(&mut d, "/net/route[dst=30][via=c]/metric").as_deref(),
        Some("4")
    );
}

#[test]
fn a_key_in_the_data_that_conflicts_with_the_key_of_the_path_is_refused() {
    // gNMI §3.4.5: the path says `dst=10`, the data says `dst: 99`
    let mut d = ds("keys-conflict");
    for e in [
        Edit::merge("/net/route[dst=10][via=a]", "dst: \"99\"\nmetric: 5\n"),
        Edit::replace("/net/route[dst=10][via=a]", "dst: \"99\"\nvia: a\n"),
    ] {
        let err = d.apply("a", Store::Running, &[e]).unwrap_err();
        assert!(
            matches!(err, Error::Validation(_) | Error::Constraint(_)),
            "{err}"
        );
    }
    assert_eq!(routes(&mut d), "10a,10b,20a");
    assert_eq!(
        get(&mut d, "/net/route[dst=10][via=a]/metric").as_deref(),
        Some("1")
    );
}

#[test]
fn union_replace_replaces_the_store_by_the_union_of_the_updates() {
    let mut d = ds("union-ok");
    d.union_replace(
        "a",
        Store::Running,
        &[
            ("/system", "hostname: r7\n"),
            ("/system", "mtu: 900\n"),
            ("/system", "mtu: 900\n"), // the same value twice is no conflict
            ("/other", "x: y\n"),
            ("/fw", "cipher: [p]\n"),
            ("/fw", "cipher: [q]\n"), // the values of a leaf-list are joined
        ],
    )
    .unwrap();
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r7"));
    assert_eq!(get(&mut d, "/system/mtu").as_deref(), Some("900"));
    assert_eq!(get(&mut d, "/other/x").as_deref(), Some("y"));
    assert_eq!(order(&mut d, "/fw/cipher"), "pq");
    assert_eq!(
        get(&mut d, "/system/user[name=ann]/uid"),
        None,
        "the old data is gone"
    );
    assert_eq!(routes(&mut d), "", "also the other containers");
}

#[test]
fn union_replace_refuses_two_values_for_one_leaf_and_keeps_the_store() {
    let mut d = ds("union-conflict");
    for updates in [
        vec![
            ("/system", "hostname: r7\nmtu: 900\n"),
            ("/system", "mtu: 1000\n"),
        ],
        vec![
            ("/system", "hostname: r7\n"),
            ("/system/user[name=zed]", "name: zed\nuid: 1\n"),
            ("/system/user[name=zed]", "uid: 2\n"),
        ],
    ] {
        let e = d.union_replace("a", Store::Running, &updates).unwrap_err();
        assert!(matches!(e, Error::Conflict(_)), "{e}");
    }
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r1"));
    assert_eq!(get(&mut d, "/system/mtu").as_deref(), Some("1500"));
    assert_eq!(routes(&mut d), "10a,10b,20a");
}

#[test]
fn union_replace_refuses_a_bad_value_a_missing_mandatory_leaf_and_a_lock() {
    let mut d = ds("union-bad");
    let e = d
        .union_replace(
            "a",
            Store::Running,
            &[("/system", "hostname: r7\nmtu: 70000\n")],
        )
        .unwrap_err();
    assert!(
        matches!(
            e,
            Error::Validation(_) | Error::Constraint(_) | Error::InvalidValue(_)
        ),
        "{e}"
    );
    // the container `system` exists, so its mandatory leaf `hostname` must be there
    let e = d
        .union_replace("a", Store::Running, &[("/system", "mtu: 5\n")])
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::Constraint(_)),
        "{e}"
    );
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r1"));
    d.lock_subtree("b", Store::Running, "/other", None).unwrap();
    let e = d
        .union_replace("a", Store::Running, &[("/system", "hostname: r7\n")])
        .unwrap_err();
    assert!(matches!(e, Error::InUse(_)), "{e}");
    assert_eq!(get(&mut d, "/system/hostname").as_deref(), Some("r1"));
}

#[test]
fn union_replace_of_the_candidate_may_leave_a_mandatory_leaf_out() {
    let mut d = ds("union-candidate");
    d.union_replace("a", Store::Candidate, &[("/other", "x: y\n")])
        .unwrap();
    assert_eq!(d.get(Store::Candidate, "/other/x").as_deref(), Some("y"));
}
