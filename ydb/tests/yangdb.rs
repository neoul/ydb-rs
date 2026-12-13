//! Yangdb: running, candidate and startup with locks, transactions, commit,
//! discard, copy, diff, files, and the snapshot + log persistence.

use ydb::{Error, Layer, Op, SchemaSet, Store, Yangdb};

const YANG: &str = "module sys { yang-version 1.1; namespace \"urn:s\"; prefix s;
  container system {
    leaf hostname { type string; mandatory true; }
    leaf mtu { type uint16; }
    container ntp { leaf enabled { type boolean; } }
    list user { key name; leaf name { type string; } leaf uid { type uint8; } }
  }
  container other { leaf x { type string; } }
  container feature { leaf mode { type string; }
    leaf extra { type string; when \"../mode = 'on'\"; } }
  container pick { choice c { case a { leaf a { type string; } } case b { leaf b { type string; } } } }
}";

fn build(tag: String) -> impl Fn() -> SchemaSet {
    move || {
        let dir = std::env::temp_dir().join(format!("ydb-ds-{}-{tag}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("sys.yang"), YANG).unwrap();
        let mut s = SchemaSet::new();
        s.load_file(dir.join("sys.yang")).unwrap();
        s
    }
}

fn ds(tag: &str) -> Yangdb {
    Yangdb::new(build(tag.into()))
}

fn tmp(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("ydb-dsdir-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

const GOOD: &str = "system: {hostname: r1, mtu: 1500}\n";

// --- editing and validation -------------------------------------------------------

#[test]
fn edit_changes_a_store_and_reports_the_changes() {
    let mut d = ds("edit");
    let ch = d.edit("a", Store::Running, "/", GOOD).unwrap();
    assert!(ch.iter().any(|c| c.op == Op::Create));
    assert_eq!(
        d.get(Store::Running, "/system/mtu").as_deref(),
        Some("1500")
    );
    assert_eq!(
        d.get(Store::Candidate, "/system/mtu"),
        None,
        "other stores unchanged"
    );
    let ch = d
        .edit("a", Store::Running, "/system", "mtu: 9000\n")
        .unwrap();
    assert_eq!(ch.len(), 1);
    assert_eq!(ch[0].op, Op::Replace);
}

#[test]
fn running_is_restored_when_a_change_makes_it_invalid() {
    let mut d = ds("invalid");
    d.edit("a", Store::Running, "/", GOOD).unwrap();
    // missing mandatory hostname after removal
    let e = d
        .remove("a", Store::Running, "/system/hostname")
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::Constraint(_)),
        "{e}"
    );
    assert_eq!(
        d.get(Store::Running, "/system/hostname").as_deref(),
        Some("r1")
    );
    // wrong type
    assert!(d
        .edit("a", Store::Running, "/", "system: {mtu: abc}\n")
        .is_err());
    assert_eq!(
        d.get(Store::Running, "/system/mtu").as_deref(),
        Some("1500")
    );
}

#[test]
fn candidate_may_be_incomplete_until_it_is_committed() {
    let mut d = ds("cand");
    d.edit("a", Store::Candidate, "/", "system: {mtu: 1}\n")
        .unwrap();
    assert!(!d.validate(Store::Candidate).is_empty());
    let e = d.commit("a").unwrap_err();
    assert_eq!(e.error_path().as_deref(), Some(".system.hostname"), "{e}");
    assert!(d.root(Store::Running).is_empty(), "running untouched");
}

#[test]
fn a_transaction_closure_that_fails_leaves_nothing_behind() {
    let mut d = ds("txfail");
    d.edit("a", Store::Running, "/", GOOD).unwrap();
    let e = d
        .transaction("a", Store::Running, "/system", |db| {
            db.set("/system/mtu", "1")?;
            db.set("/system/mtu", "not a number")?;
            Ok(())
        })
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::Constraint(_)),
        "{e}"
    );
    assert_eq!(
        d.get(Store::Running, "/system/mtu").as_deref(),
        Some("1500")
    );
    // success: two edits are one unit
    let ch = d
        .transaction("a", Store::Running, "/system", |db| {
            db.set("/system/mtu", "1")?;
            db.set("/system/ntp/enabled", "true")?;
            Ok(())
        })
        .unwrap();
    assert_eq!(ch.len(), 2);
}

// --- commit, discard, copy ---------------------------------------------------------

#[test]
fn commit_makes_running_equal_to_candidate_and_discard_reverts_candidate() {
    let mut d = ds("commit");
    d.edit("a", Store::Candidate, "/", GOOD).unwrap();
    d.commit("a").unwrap();
    assert_eq!(
        d.get(Store::Running, "/system/hostname").as_deref(),
        Some("r1")
    );
    assert!(d
        .diff(Store::Running, Store::Candidate, "/")
        .unwrap()
        .is_empty());
    d.edit("a", Store::Candidate, "/system", "mtu: 1\n")
        .unwrap();
    assert_eq!(
        d.diff(Store::Running, Store::Candidate, "/").unwrap().len(),
        1
    );
    d.discard("a").unwrap();
    assert_eq!(
        d.get(Store::Candidate, "/system/mtu").as_deref(),
        Some("1500")
    );
    assert!(d
        .diff(Store::Running, Store::Candidate, "/")
        .unwrap()
        .is_empty());
}

#[test]
fn commit_subtree_applies_only_that_subtree() {
    let mut d = ds("commitsub");
    d.edit(
        "a",
        Store::Running,
        "/",
        "system: {hostname: r1}\nother: {x: old}\n",
    )
    .unwrap();
    d.discard("a").unwrap();
    d.edit(
        "a",
        Store::Candidate,
        "/",
        "system: {mtu: 5}\nother: {x: new}\n",
    )
    .unwrap();
    d.commit_subtree("a", "/system").unwrap();
    assert_eq!(d.get(Store::Running, "/system/mtu").as_deref(), Some("5"));
    assert_eq!(
        d.get(Store::Running, "/other/x").as_deref(),
        Some("old"),
        "outside the subtree"
    );
    d.discard_subtree("a", "/other").unwrap();
    assert_eq!(d.get(Store::Candidate, "/other/x").as_deref(), Some("old"));
    assert_eq!(
        d.get(Store::Candidate, "/system/mtu").as_deref(),
        Some("5"),
        "outside discard"
    );
}

#[test]
fn a_subtree_missing_in_the_source_is_removed_from_the_target() {
    let mut d = ds("copymissing");
    d.edit(
        "a",
        Store::Running,
        "/",
        "system: {hostname: r1}\nother: {x: 1}\n",
    )
    .unwrap();
    d.discard("a").unwrap();
    d.remove("a", Store::Candidate, "/other").unwrap();
    d.commit_subtree("a", "/other").unwrap();
    assert!(d.root(Store::Running).at("/other").is_none());
}

#[test]
fn copy_replaces_the_whole_target_and_rejects_an_invalid_result() {
    let mut d = ds("copy");
    d.edit("a", Store::Candidate, "/", GOOD).unwrap();
    d.copy("a", Store::Candidate, Store::Startup).unwrap();
    assert_eq!(
        d.get(Store::Startup, "/system/mtu").as_deref(),
        Some("1500")
    );
    d.edit("a", Store::Candidate, "/", "other: {x: 1}\n")
        .unwrap();
    d.remove("a", Store::Candidate, "/system").unwrap();
    // candidate now lacks a mandatory hostname (no system container: allowed) -> copy ok
    d.copy("a", Store::Candidate, Store::Startup).unwrap();
    assert!(d.root(Store::Startup).at("/system").is_none());
    // an invalid candidate cannot be copied into a store that must be valid
    d.edit("a", Store::Candidate, "/", "system: {mtu: 1}\n")
        .unwrap();
    assert!(d.copy("a", Store::Candidate, Store::Startup).is_err());
    assert!(d.root(Store::Startup).at("/system").is_none(), "restored");
}

#[test]
fn diff_lists_creates_replaces_and_deletes() {
    let mut d = ds("diff");
    d.edit(
        "a",
        Store::Running,
        "/",
        "system: {hostname: r1, mtu: 1, user: [{name: a, uid: 1}, {name: b, uid: 2}]}\n",
    )
    .unwrap();
    d.discard("a").unwrap();
    d.edit(
        "a",
        Store::Candidate,
        "/system",
        "hostname: r2\nntp: {enabled: true}\nuser: [{name: b, uid: 3}]\n",
    )
    .unwrap();
    d.remove("a", Store::Candidate, "/system/mtu").unwrap();
    d.remove("a", Store::Candidate, "/system/user[name=a]")
        .unwrap();
    let ch = d.diff(Store::Running, Store::Candidate, "/").unwrap();
    let find = |op: Op, p: &str| ch.iter().any(|c| c.op == op && c.path.to_string() == p);
    assert!(find(Op::Replace, ".system.hostname"), "{ch:?}");
    assert!(find(Op::Create, ".system.ntp"), "{ch:?}");
    assert!(find(Op::Delete, ".system.mtu"), "{ch:?}");
    assert!(find(Op::Delete, ".system.user[name=a]"), "{ch:?}");
    assert!(find(Op::Replace, ".system.user[name=b].uid"), "{ch:?}");
    // below a path only
    let sub = d
        .diff(Store::Running, Store::Candidate, "/system/ntp")
        .unwrap();
    assert_eq!(sub.len(), 1);
    assert!(d
        .diff(Store::Running, Store::Candidate, "/nope")
        .unwrap()
        .is_empty());
}

// --- what a modification cleans up (RFC 7950 8.2, 8.3.2) ---------------------------

#[test]
fn data_written_under_a_false_when_is_refused_and_the_store_is_unchanged() {
    let mut d = ds("when-refuse");
    let e = d
        .edit("a", Store::Running, "/feature", "mode: off\nextra: x\n")
        .unwrap_err();
    assert_eq!(
        (e.layer(), e.code(), e.error_tag()),
        (Layer::Schema, "invalid", "unknown-element"),
        "{e}"
    );
    assert_eq!(e.error_path().as_deref(), Some(".feature.extra"));
    assert_eq!(
        e.error_info(),
        [("bad-element".to_owned(), "extra".to_owned())]
    );
    assert!(e.message().contains("`when` is false"), "{e}");
    assert_eq!(d.get(Store::Running, "/feature/mode"), None);
    // the same data with a true `when` is accepted
    d.edit("a", Store::Running, "/feature", "mode: on\nextra: x\n")
        .unwrap();
    assert_eq!(
        d.get(Store::Running, "/feature/extra").as_deref(),
        Some("x")
    );
}

#[test]
fn a_change_that_makes_a_when_false_deletes_the_node() {
    let mut d = ds("when-delete");
    d.edit("a", Store::Running, "/feature", "mode: on\nextra: x\n")
        .unwrap();
    let ch = d
        .edit("a", Store::Running, "/feature", "mode: off\n")
        .unwrap();
    assert_eq!(d.get(Store::Running, "/feature/extra"), None);
    assert_eq!(
        d.get(Store::Running, "/feature/mode").as_deref(),
        Some("off")
    );
    assert!(
        ch.iter()
            .any(|c| c.op == Op::Delete && c.path.to_string().ends_with("extra")),
        "{ch:?}"
    );
}

#[test]
fn creating_data_in_a_case_deletes_the_other_cases() {
    let mut d = ds("choice");
    d.edit("a", Store::Running, "/pick", "a: 1\n").unwrap();
    let ch = d.edit("a", Store::Running, "/pick", "b: 2\n").unwrap();
    assert_eq!(d.get(Store::Running, "/pick/a"), None);
    assert_eq!(d.get(Store::Running, "/pick/b").as_deref(), Some("2"));
    assert!(ch.iter().any(|c| c.op == Op::Delete), "{ch:?}");
}

#[test]
fn one_request_with_data_in_two_cases_is_invalid() {
    let mut d = ds("choice-two");
    let e = d
        .edit("a", Store::Running, "/pick", "a: 1\nb: 2\n")
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::Constraint(_)),
        "{e}"
    );
    assert_eq!(d.get(Store::Running, "/pick/a"), None);
}

// --- locks --------------------------------------------------------------------------

fn denied<T: std::fmt::Debug>(r: Result<T, Error>) -> Error {
    let e = r.unwrap_err();
    assert!(matches!(e, Error::LockDenied { .. }), "{e}");
    e
}

#[test]
fn a_whole_store_lock_stops_other_sessions_from_changing_that_store_only() {
    let mut d = ds("lock");
    d.lock("a", Store::Running).unwrap();
    let e = d.edit("b", Store::Running, "/", GOOD).unwrap_err();
    assert!(matches!(e, Error::InUse(_)), "{e}");
    assert_eq!(e.error_tag(), "in-use");
    assert_eq!(e.error_app_tag(), Some("locked"));
    d.edit("a", Store::Running, "/", GOOD).unwrap(); // the holder may
    d.edit("b", Store::Candidate, "/", GOOD).unwrap(); // another store is free
    let e = denied(d.lock("b", Store::Running));
    assert_eq!(e.error_tag(), "lock-denied");
    assert_eq!(e.lock_owner(), Some("a"));
    assert!(
        matches!(d.commit("b"), Err(Error::InUse(_))),
        "commit writes running"
    );
    d.unlock("a", Store::Running).unwrap();
    d.edit("b", Store::Running, "/system", "mtu: 2\n").unwrap();
    let e = d.unlock("a", Store::Running).unwrap_err();
    assert!(matches!(e, Error::InvalidValue(_)), "not held: {e}");
    assert_eq!(e.error_tag(), "invalid-value");
}

#[test]
fn a_subtree_lock_blocks_only_overlapping_paths() {
    let mut d = ds("sublock");
    d.edit(
        "a",
        Store::Running,
        "/",
        "system: {hostname: r1}\nother: {x: 1}\n",
    )
    .unwrap();
    d.lock_subtree("a", Store::Running, "/system", None)
        .unwrap();
    // overlapping: inside, the node itself, and a parent (the root)
    assert!(matches!(
        d.edit("b", Store::Running, "/system", "mtu: 1\n"),
        Err(Error::InUse(_))
    ));
    assert!(matches!(
        d.remove("b", Store::Running, "/system/mtu"),
        Err(Error::InUse(_))
    ));
    assert!(matches!(
        d.edit("b", Store::Running, "/", "other: {x: 2}\n"),
        Err(Error::InUse(_))
    ));
    denied(d.lock("b", Store::Running)); // whole vs part
                                         // disjoint: free
    d.edit("b", Store::Running, "/other", "x: 2\n").unwrap();
    let id = d.lock_subtree("b", Store::Running, "/other", None).unwrap();
    // commit of a disjoint subtree by a third session is refused only where locked
    d.edit(
        "c",
        Store::Candidate,
        "/",
        "system: {hostname: r1}\nother: {x: 3}\n",
    )
    .unwrap();
    assert!(matches!(
        d.commit_subtree("c", "/other"),
        Err(Error::InUse(_))
    ));
    d.unlock_id("b", id).unwrap();
    d.commit_subtree("c", "/other").unwrap();
}

#[test]
fn whole_and_partial_locks_refuse_each_other_even_in_one_session() {
    let mut d = ds("samesession");
    // whole first: the same session cannot add a partial lock, nor another whole lock
    d.lock("a", Store::Running).unwrap();
    denied(d.lock_subtree("a", Store::Running, "/system", None));
    denied(d.lock("a", Store::Running));
    d.unlock("a", Store::Running).unwrap();
    // partial first: the same session cannot take the whole store
    d.lock_subtree("a", Store::Running, "/system", None)
        .unwrap();
    let e = denied(d.lock("a", Store::Running));
    assert_eq!(e.lock_owner(), Some("a"));
    // a partial lock on another store is unaffected
    d.lock("a", Store::Candidate).unwrap();
}

#[test]
fn one_session_may_hold_overlapping_subtree_locks_each_with_its_own_id() {
    let mut d = ds("overlap");
    let l1 = d
        .lock_subtree("a", Store::Running, "/system", None)
        .unwrap();
    let l2 = d
        .lock_subtree("a", Store::Running, "/system/mtu", None)
        .unwrap();
    assert_ne!(l1, l2);
    // another session is refused on both
    denied(d.lock_subtree("b", Store::Running, "/system", None));
    // releasing one lock leaves the overlap protected by the other (RFC 5717 §2.4.1)
    d.unlock_id("a", l1).unwrap();
    denied(d.lock_subtree("b", Store::Running, "/system/mtu", None));
    d.unlock_id("a", l2).unwrap();
    d.lock_subtree("b", Store::Running, "/system", None)
        .unwrap();
}

#[test]
fn lock_ids_can_be_chosen_are_unique_and_only_the_owner_can_unlock() {
    let mut d = ds("lockid");
    assert_eq!(
        d.lock_subtree("a", Store::Running, "/system", Some(42))
            .unwrap(),
        42
    );
    assert_eq!(d.locks()[0].id, 42);
    // an id in use is refused, also for another store or session
    let e = d
        .lock_subtree("b", Store::Candidate, "/other", Some(42))
        .unwrap_err();
    assert!(matches!(e, Error::InvalidValue(_)), "{e}");
    // generated ids never collide with a chosen one
    let g = d
        .lock_subtree("b", Store::Candidate, "/other", None)
        .unwrap();
    assert_ne!(g, 42);
    // only the owner may unlock; an unknown id is invalid-value too
    assert!(matches!(d.unlock_id("b", 42), Err(Error::InvalidValue(_))));
    assert!(matches!(d.unlock_id("a", 999), Err(Error::InvalidValue(_))));
    d.unlock_id("a", 42).unwrap();
    assert!(matches!(d.unlock_id("a", 42), Err(Error::InvalidValue(_))));
}

#[test]
fn release_drops_all_locks_of_a_session() {
    let mut d = ds("release");
    d.lock("a", Store::Running).unwrap();
    d.lock_subtree("a", Store::Candidate, "/system", None)
        .unwrap();
    assert_eq!(d.locks().len(), 2);
    assert_eq!(d.release("a"), 2);
    assert!(d.locks().is_empty());
    d.lock("b", Store::Running).unwrap();
}

// --- files --------------------------------------------------------------------------

#[test]
fn save_and_load_round_trip_a_store_through_a_file() {
    let dir = tmp("files");
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("running.yaml");
    let mut d = ds("files");
    d.edit("a", Store::Running, "/", GOOD).unwrap();
    d.save(Store::Running, &f).unwrap();
    d.load("a", Store::Startup, &f).unwrap();
    assert_eq!(
        d.get(Store::Startup, "/system/hostname").as_deref(),
        Some("r1")
    );
    assert!(d
        .diff(Store::Running, Store::Startup, "/")
        .unwrap()
        .is_empty());
}

#[test]
fn loading_a_bad_file_leaves_the_store_as_it_was() {
    let dir = tmp("badfile");
    std::fs::create_dir_all(&dir).unwrap();
    let mut d = ds("badfile");
    d.edit("a", Store::Running, "/", GOOD).unwrap();
    std::fs::write(dir.join("bad.yaml"), "system: {mtu: abc}\n").unwrap();
    assert!(d.load("a", Store::Running, dir.join("bad.yaml")).is_err());
    std::fs::write(dir.join("nohost.yaml"), "system: {mtu: 1}\n").unwrap();
    assert!(
        d.load("a", Store::Running, dir.join("nohost.yaml"))
            .is_err(),
        "invalid for running"
    );
    assert!(d
        .load("a", Store::Running, dir.join("missing.yaml"))
        .is_err());
    assert_eq!(
        d.get(Store::Running, "/system/mtu").as_deref(),
        Some("1500")
    );
}

// --- persistence: snapshot + log ------------------------------------------------------

#[test]
fn changes_survive_a_restart_through_the_log() {
    let dir = tmp("log");
    {
        let mut d = Yangdb::open(&dir, build("log".into())).unwrap();
        d.edit(
            "a",
            Store::Running,
            "/",
            "system: {hostname: r1, mtu: 1, user: [{name: a, uid: 1}]}\n",
        )
        .unwrap();
        d.edit(
            "a",
            Store::Running,
            "/system",
            "mtu: 2\nntp: {enabled: true}\n",
        )
        .unwrap();
        d.remove("a", Store::Running, "/system/user[name=a]")
            .unwrap();
        d.edit("a", Store::Candidate, "/", "other: {x: c}\n")
            .unwrap();
    }
    let mut d = Yangdb::open(&dir, build("log2".into())).unwrap();
    assert_eq!(d.get(Store::Running, "/system/mtu").as_deref(), Some("2"));
    assert_eq!(
        d.get(Store::Running, "/system/ntp/enabled").as_deref(),
        Some("true")
    );
    assert!(d.root(Store::Running).at("/system/user[name=a]").is_none());
    assert_eq!(d.get(Store::Candidate, "/other/x").as_deref(), Some("c"));
    assert!(d.root(Store::Startup).is_empty());
}

#[test]
fn a_checkpoint_writes_a_snapshot_and_empties_the_log() {
    let dir = tmp("ckpt");
    let mut d = Yangdb::open(&dir, build("ckpt".into())).unwrap();
    d.edit("a", Store::Running, "/", GOOD).unwrap();
    assert!(std::fs::metadata(dir.join("running.log")).unwrap().len() > 0);
    d.checkpoint().unwrap();
    assert_eq!(std::fs::metadata(dir.join("running.log")).unwrap().len(), 0);
    assert!(dir.join("running.yaml").exists());
    d.edit("a", Store::Running, "/system", "mtu: 7\n").unwrap();
    drop(d);
    let mut d = Yangdb::open(&dir, build("ckpt2".into())).unwrap();
    assert_eq!(
        d.get(Store::Running, "/system/hostname").as_deref(),
        Some("r1"),
        "from the snapshot"
    );
    assert_eq!(
        d.get(Store::Running, "/system/mtu").as_deref(),
        Some("7"),
        "from the log"
    );
}

#[test]
fn a_failed_transaction_is_not_logged_and_a_torn_last_line_is_ignored() {
    let dir = tmp("torn");
    {
        let mut d = Yangdb::open(&dir, build("torn".into())).unwrap();
        d.edit("a", Store::Running, "/", GOOD).unwrap();
        assert!(d
            .edit("a", Store::Running, "/system", "mtu: abc\n")
            .is_err());
    }
    let log = dir.join("running.log");
    let n = std::fs::read_to_string(&log).unwrap().lines().count();
    assert_eq!(n, 1, "only the good transaction");
    let mut text = std::fs::read_to_string(&log).unwrap();
    text.push_str("{\"seq\": 9, \"chan"); // a crash while writing
    std::fs::write(&log, text).unwrap();
    let mut d = Yangdb::open(&dir, build("torn2".into())).unwrap();
    assert_eq!(
        d.get(Store::Running, "/system/mtu").as_deref(),
        Some("1500")
    );
}

#[test]
fn checkpoint_needs_persistence_and_a_bad_log_is_an_error() {
    let mut d = ds("nopersist");
    assert!(d.checkpoint().is_err());
    let dir = tmp("badlog");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("running.log"),
        "{\"seq\":1,\"changes\":[{\"op\":\"x\",\"path\":\".a\"}]}\n",
    )
    .unwrap();
    assert!(Yangdb::open(&dir, build("badlog".into())).is_err());
}
