//! A schema attached at a path (phase 1 of docs/yang-datastore-design.md). Each
//! rule has a case that works and one that is rejected or not covered.

use std::sync::Arc;

use ydb::{Error, SchemaSet, Ydb};

const ROUTER: &str = "module router { yang-version 1.1; namespace \"urn:r\"; prefix r;
  container system {
    leaf hostname { type string { length 1..8; } mandatory true; }
    leaf mtu { type uint16 { range 64..9000; } default 1500; }
    leaf mode { type string; }
    leaf extra { type string; when \"../mode = 'x'\"; }
    must 'not(mtu = 100)' { error-message \"mtu 100 is reserved\"; }
  }
  list iface { key name; leaf name { type string; } leaf up { type boolean; } }
  leaf version { type string; }
}";

fn schema(test: &str) -> Arc<SchemaSet> {
    let dir = std::env::temp_dir().join(format!("ydb-attach-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("router.yang");
    std::fs::write(&f, ROUTER).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap();
    Arc::new(s)
}

fn db(test: &str, at: &str) -> Ydb {
    let mut d = Ydb::new(test);
    d.attach(at, schema(test)).unwrap();
    d
}

fn issues(d: &Ydb) -> Vec<String> {
    d.validate()
        .iter()
        .map(|i| format!("{}: {}", i.path, i.message))
        .collect()
}

const DEVICES: &str = "devices:
  device:
    - name: r1
      config:
        system: {hostname: edge1, mtu: 1400}
    - name: r2
      config:
        system: {hostname: edge2}
";

// --- attach / detach -------------------------------------------------------------

#[test]
fn attach_records_the_path_and_detach_removes_it() {
    let mut d = db("list", "/devices/device[name=*]/config");
    assert_eq!(d.attached(), [".devices.device[name=*].config"]);
    assert!(d.detach("/devices/device[name=*]/config").unwrap());
    assert!(d.attached().is_empty());
    assert!(
        !d.detach("/devices/device[name=*]/config").unwrap(),
        "already gone"
    );
}

#[test]
fn attach_rejects_the_root_a_list_entry_end_and_overlaps() {
    let mut d = Ydb::new("bad");
    let s = schema("bad");
    assert!(matches!(
        d.attach("/", s.clone()),
        Err(Error::InvalidPath(_))
    ));
    assert!(matches!(
        d.attach("/devices/device[name=*]", s.clone()),
        Err(Error::InvalidPath(_))
    ));
    assert!(
        d.attach("/a/b[0]", s.clone()).is_err(),
        "an index is not a pattern"
    );
    d.attach("/devices/device[name=*]/config", s.clone())
        .unwrap();
    let e = d
        .attach("/devices/device[name=r1]/config", s.clone())
        .unwrap_err();
    assert!(e.to_string().contains("overlaps"), "{e}");
    d.attach("/other", s).unwrap();
}

#[test]
fn one_schema_can_be_attached_at_several_paths() {
    let mut d = Ydb::new("several");
    let s = schema("several");
    d.attach("/a", s.clone()).unwrap();
    d.attach("/b", s).unwrap();
    d.write("a: {system: {hostname: one}}\nb: {system: {hostname: two}}\n")
        .unwrap();
    assert_eq!(d.get("/a/system/hostname").as_deref(), Some("one"));
    assert_eq!(d.get("/b/system/hostname").as_deref(), Some("two"));
}

// --- writing ---------------------------------------------------------------------

#[test]
fn a_document_writes_through_the_wildcard_into_every_entry() {
    let mut d = db("write", "/devices/device[name=*]/config");
    d.write(DEVICES).unwrap();
    assert_eq!(
        d.get("/devices/device[name=r1]/config/system/hostname")
            .as_deref(),
        Some("edge1")
    );
    assert_eq!(
        d.get("/devices/device[name=r2]/config/system/hostname")
            .as_deref(),
        Some("edge2")
    );
    assert!(d.validate().is_empty(), "{:?}", issues(&d));
}

#[test]
fn a_value_that_breaks_the_attached_schema_is_rejected_and_nothing_changes() {
    let mut d = db("reject", "/devices/device[name=*]/config");
    let e = d
        .write("devices:\n  device:\n    - name: r1\n      config:\n        system: {hostname: far-too-long-name}\n")
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::Constraint(_)),
        "{e}"
    );
    assert!(d.node("/devices").is_none(), "nothing was written");
}

#[test]
fn an_unknown_node_is_rejected_inside_the_mount_but_not_outside() {
    let mut d = db("strict", "/devices/device[name=*]/config");
    assert!(d
        .write("devices:\n  device:\n    - name: r1\n      config:\n        nothing: 1\n")
        .is_err());
    // No schema covers the rest of the tree.
    d.write("other: {anything: 1}\ndevices:\n  device:\n    - {name: r1, note: free}\n")
        .unwrap();
    assert_eq!(d.get("/other/anything").as_deref(), Some("1"));
}

#[test]
fn a_write_by_path_inside_the_mount_is_checked() {
    let mut d = db("path", "/devices/device[name=*]/config");
    d.set("/devices/device[name=r1]/config/system/mtu", "1400")
        .unwrap();
    assert_eq!(
        d.get("/devices/device[name=r1]/config/system/mtu")
            .as_deref(),
        Some("1400")
    );
    let e = d
        .set("/devices/device[name=r1]/config/system/mtu", "10")
        .unwrap_err();
    assert!(
        matches!(e, Error::Validation(_) | Error::Constraint(_)),
        "{e}"
    );
    assert_eq!(
        d.get("/devices/device[name=r1]/config/system/mtu")
            .as_deref(),
        Some("1400")
    );
}

#[test]
fn a_write_by_path_creates_the_list_entries_on_the_way() {
    let mut d = db("create", "/devices/device[name=*]/config");
    d.set("/devices/device[name=r9]/config/version", "1")
        .unwrap();
    assert_eq!(
        d.get("/devices/device[name=r9]/config/version").as_deref(),
        Some("1")
    );
    assert!(
        d.node("/devices/device[name=r9]/name").is_some(),
        "the entry has its key"
    );
}

#[test]
fn a_list_inside_the_mount_is_keyed_by_the_attached_schema() {
    let mut d = db("innerlist", "/cfg");
    d.write("cfg:\n  iface:\n    - {name: eth0, up: true}\n    - {name: eth1, up: false}\n")
        .unwrap();
    assert_eq!(d.get("/cfg/iface[name=eth1]/up").as_deref(), Some("false"));
    assert!(
        d.set("/cfg/iface[name=eth2]/up", "maybe").is_err(),
        "not a boolean"
    );
}

// --- reading ---------------------------------------------------------------------

#[test]
fn a_default_of_the_attached_schema_is_read() {
    let mut d = db("default", "/devices/device[name=*]/config");
    d.write(DEVICES).unwrap();
    assert_eq!(
        d.get("/devices/device[name=r2]/config/system/mtu")
            .as_deref(),
        Some("1500")
    );
    assert_eq!(
        d.get("/devices/device[name=r2]/config/system/nothing"),
        None
    );
}

// --- validation ------------------------------------------------------------------

#[test]
fn validate_checks_each_instance_with_paths_from_the_root() {
    let mut d = db("validate", "/devices/device[name=*]/config");
    d.write("devices:\n  device:\n    - name: r1\n      config: {system: {mtu: 1400}}\n    - name: r2\n      config: {system: {hostname: ok}}\n").unwrap();
    let i = issues(&d);
    assert_eq!(i.len(), 1, "{i:?}");
    assert!(
        i[0].starts_with(".devices.device[name=r1].config.system.hostname:"),
        "{i:?}"
    );
    assert!(i[0].contains("mandatory"), "{i:?}");
}

#[test]
fn must_and_when_of_the_attached_schema_see_only_the_subtree() {
    let mut d = db("xpath", "/devices/device[name=*]/config");
    d.write("devices:\n  device:\n    - name: r1\n      config: {system: {hostname: a, mtu: 100}}\n    - name: r2\n      config: {system: {hostname: b, mode: y, extra: e}}\n").unwrap();
    let i = issues(&d);
    assert_eq!(i.len(), 2, "{i:?}");
    assert!(
        i.iter()
            .any(|m| m.contains("mtu 100 is reserved") && m.contains("device[name=r1]")),
        "{i:?}"
    );
    assert!(
        i.iter()
            .any(|m| m.contains("`when ../mode = 'x'` is false") && m.contains("device[name=r2]")),
        "{i:?}"
    );
}

#[test]
fn the_root_schema_does_not_see_the_attached_subtree() {
    // The root schema knows `devices/device` but not `config`; strict mode would
    // reject `config` if it were not left to the attached schema.
    let dir = std::env::temp_dir().join(format!("ydb-attach-{}-rootschema", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("top.yang");
    std::fs::write(
        &f,
        "module top { yang-version 1.1; namespace \"urn:t\"; prefix t;
      container devices { list device { key name; leaf name { type string; } } } }",
    )
    .unwrap();
    let mut d = Ydb::new("rootschema");
    d.load_yang(&f).unwrap();
    d.attach("/devices/device[name=*]/config", schema("rootschema"))
        .unwrap();
    d.write(DEVICES).unwrap();
    assert!(d.validate().is_empty(), "{:?}", issues(&d));
    // The root schema still checks what is its own.
    assert!(d
        .write("devices:\n  device:\n    - {name: r3, bogus: 1}\n")
        .is_err());
}

#[test]
fn validate_without_an_instance_is_empty() {
    let d = db("noinstance", "/devices/device[name=*]/config");
    assert!(d.validate().is_empty());
}
