//! YANG-style data: keyed lists, leaf-lists, typed leaves, key predicates.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use ydb::{Error, LeafType, Ydb};

const IETF_INTERFACES: &str = r#"
interfaces:
  interface: !ydb!list:name
    - name: eth10
      type: ethernetCsmacd
      enabled: !ydb!boolean true
      mtu: !ydb!uint16 1500
    - name: eth2
      enabled: !ydb!boolean false
  dns: !ydb!leaf-list [1.1.1.1, 8.8.8.8, 1.1.1.1]
routing:
  route: !ydb!list:prefix;next-hop
    - {prefix: 10.0.0.0/8, next-hop: 192.0.2.1, metric: 10}
    - {prefix: 10.0.0.0/8, next-hop: 192.0.2.2, metric: 20}
"#;

fn db() -> Ydb {
    let mut db = Ydb::new("yang");
    db.write(IETF_INTERFACES).unwrap();
    db
}

#[test]
fn keyed_access_in_both_syntaxes() {
    let mut db = db();
    assert_eq!(
        db.get(".interfaces.interface[name=eth10].mtu").as_deref(),
        Some("1500")
    );
    assert_eq!(
        db.get("/interfaces/interface[name=eth10]/mtu").as_deref(),
        Some("1500")
    );
    assert_eq!(
        db.get("/interfaces/interface/eth2/enabled").as_deref(),
        Some("false")
    ); // libydb style
    assert_eq!(
        db.get(".routing.route[prefix=10.0.0.0/8][next-hop=192.0.2.2].metric")
            .as_deref(),
        Some("20")
    );
    assert_eq!(
        db.get("/routing/route[next-hop=192.0.2.1][prefix=10.0.0.0/8]/metric")
            .as_deref(),
        Some("10")
    );
    let names: Vec<String> = db
        .query(".interfaces.interface[]")
        .unwrap()
        .iter()
        .map(|(p, _)| p.to_string())
        .collect();
    assert_eq!(
        names,
        [
            ".interfaces.interface[name=eth10]",
            ".interfaces.interface[name=eth2]"
        ]
    );
    let all: Vec<String> = db
        .query(".routing.route[prefix=10.0.0.0/8]")
        .unwrap()
        .iter()
        .map(|(p, _)| p.to_slash())
        .collect();
    assert_eq!(
        all,
        [
            "/routing/route[prefix=10.0.0.0/8][next-hop=192.0.2.1]",
            "/routing/route[prefix=10.0.0.0/8][next-hop=192.0.2.2]"
        ]
    );
    assert_eq!(
        db.query(".interfaces.dns[]").unwrap().len(),
        2,
        "leaf-list values are unique"
    );
    assert!(db.node(".interfaces.dns[.=8.8.8.8]").is_some());
}

#[test]
fn merge_by_key() {
    let mut db = db();
    // A plain (untagged) write into an existing list merges by key.
    db.write("interfaces:\n  interface:\n    - {name: eth10, mtu: 9000, description: uplink}\n    - {name: eth3}\n").unwrap();
    assert_eq!(
        db.get(".interfaces.interface[name=eth10].mtu").as_deref(),
        Some("9000")
    );
    assert_eq!(
        db.get(".interfaces.interface[name=eth10].type").as_deref(),
        Some("ethernetCsmacd")
    );
    assert_eq!(db.node(".interfaces.interface").unwrap().len(), 3);
    // libydb mapping form also addresses entries by key.
    db.write("interfaces:\n  interface:\n    eth3: {mtu: 1400}\n")
        .unwrap();
    assert_eq!(
        db.get(".interfaces.interface[name=eth3].mtu").as_deref(),
        Some("1400")
    );
    // Path writes create entries with their key leaves.
    db.set(
        ".routing.route[prefix=0.0.0.0/0][next-hop=192.0.2.9].metric",
        "1",
    )
    .unwrap();
    assert_eq!(
        db.get(".routing.route[prefix=0.0.0.0/0][next-hop=192.0.2.9].next-hop")
            .as_deref(),
        Some("192.0.2.9")
    );
    // Wildcards write every entry.
    assert_eq!(
        db.set(".interfaces.interface[name=*].enabled", "true")
            .unwrap(),
        3
    );
    // `[+]` adds an entry placed by its own key leaves.
    db.write_path(".interfaces.interface[+] = {name: eth0, mtu: 1280}")
        .unwrap();
    assert_eq!(
        db.get(".interfaces.interface[name=eth0].mtu").as_deref(),
        Some("1280")
    );
    assert!(
        db.write_path(".interfaces.interface[+] = {mtu: 1}")
            .is_err(),
        "entry without key"
    );
    // Missing parents become a list.
    db.write_path("/system/user[name=admin]/role=super")
        .unwrap();
    assert_eq!(
        db.root().at(".system.user").unwrap().tag(),
        Some("!ydb!list:name")
    );
}

#[test]
fn keys_and_types_are_enforced() {
    let mut db = db();
    let v = |r: ydb::Result<usize>| matches!(r, Err(Error::Validation(_) | Error::Constraint(_)));
    assert!(
        v(db.set(".interfaces.interface[name=eth10].name", "eth11")),
        "key leaf change"
    );
    assert!(
        v(db.remove(".interfaces.interface[name=eth10].name")),
        "key leaf delete"
    );
    assert!(
        db.set(".interfaces.interface[name=eth10].name", "eth10")
            .is_ok(),
        "same value is fine"
    );
    assert!(v(db.write_at(
        ".interfaces.interface[name=eth10]",
        "{name: other, mtu: 1}"
    )));
    assert!(
        matches!(
            db.set(".routing.route[prefix=x].metric", "1"),
            Err(Error::PathMismatch(_))
        ),
        "every key needed"
    );
    assert!(
        v(db.set(".interfaces.interface[name=eth10].mtu", "70000")),
        "uint16 range"
    );
    assert!(
        v(db.set(".interfaces.interface[name=eth10].enabled", "yes")),
        "boolean"
    );
    assert!(
        db.write("x: !ydb!list:id\n  - {other: 1}\n").is_err(),
        "entry without key"
    );
    // An untagged write keeps the leaf's type.
    db.set(".interfaces.interface[name=eth10].mtu", "0x2328")
        .unwrap();
    assert_eq!(
        db.root()
            .at(".interfaces.interface[name=eth10].mtu")
            .unwrap()
            .tag(),
        Some("!ydb!uint16")
    );
    db.set_typed(".system.hostname-len", "12", LeafType::Uint8)
        .unwrap();
    assert!(v(db.set(".system.hostname-len", "-1")));
    // Rejected writes leave the data unchanged.
    assert_eq!(
        db.get(".interfaces.interface[name=eth10].enabled")
            .as_deref(),
        Some("true")
    );
}

#[test]
fn deletes() {
    let mut db = db();
    // An entry given with only its keys deletes the entry; with fields, the fields.
    db.delete("interfaces:\n  interface:\n    - {name: eth2}\n    - {name: eth10, mtu: }\n")
        .unwrap();
    assert!(db.node(".interfaces.interface[name=eth2]").is_none());
    assert!(db.node(".interfaces.interface[name=eth10].mtu").is_none());
    assert!(db.node(".interfaces.interface[name=eth10].type").is_some());
    // Leaf-list values are deleted by value.
    db.delete("interfaces:\n  dns: [8.8.8.8]\n").unwrap();
    assert_eq!(
        db.read::<Vec<String>>(".interfaces.dns").unwrap(),
        ["1.1.1.1"]
    );
    db.write_path(".interfaces.dns[+] = 9.9.9.9").unwrap();
    db.write_path(".interfaces.dns[+] = 9.9.9.9").unwrap();
    db.write_path(".interfaces.dns[.=4.4.4.4]").unwrap();
    assert_eq!(
        db.read::<Vec<String>>(".interfaces.dns").unwrap(),
        ["1.1.1.1", "9.9.9.9", "4.4.4.4"]
    );
    assert_eq!(db.remove(".interfaces.dns[.=9.9.9.9]").unwrap(), 1);
    assert_eq!(
        db.remove("/routing/route[prefix=10.0.0.0/8][next-hop=192.0.2.1]")
            .unwrap(),
        1
    );
    assert_eq!(db.node(".routing.route").unwrap().len(), 1);
    // `!ydb!delete` on an entry in mapping form.
    db.write("interfaces:\n  interface:\n    eth10: !ydb!delete\n")
        .unwrap();
    assert_eq!(db.node(".interfaces.interface").unwrap().len(), 0);
}

#[test]
fn output_formats() {
    let mut db = db();
    let yaml = db.dump("/").unwrap();
    assert!(yaml.starts_with("%TAG !ydb! "));
    assert!(
        yaml.contains("interface: !ydb!list:name\n    - name: eth10\n"),
        "{yaml}"
    );
    assert!(
        yaml.contains("    - name: eth10\n      enabled: !ydb!boolean true\n"),
        "keys first: {yaml}"
    );
    // Round trip through YAML keeps everything, including order and types.
    let mut copy = Ydb::new("copy");
    copy.write(&yaml).unwrap();
    assert_eq!(copy.root(), db.root());
    // RFC 7951 JSON: lists are arrays, typed leaves have JSON types.
    let j = db.to_json(".interfaces").unwrap();
    assert_eq!(j["interface"][0]["name"], "eth10");
    assert_eq!(j["interface"][0]["mtu"], 1500);
    assert_eq!(j["interface"][0]["enabled"], true);
    assert_eq!(j["dns"][1], "8.8.8.8");
}

#[derive(Debug, Serialize, Deserialize, PartialEq)]
struct Interface {
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mtu: Option<u16>,
    enabled: bool,
}

#[test]
fn serde_and_hooks() {
    let mut db = db();
    let ifs: Vec<Interface> = db.read(".interfaces.interface").unwrap();
    assert_eq!(
        ifs[0],
        Interface {
            name: "eth10".into(),
            mtu: Some(1500),
            enabled: true
        }
    );
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    db.on_write(".interfaces.interface[name=eth5]", move |_, c| {
        s.lock().unwrap().push(c.to_string())
    })
    .unwrap();
    db.write_value(
        ".interfaces.interface",
        &[Interface {
            name: "eth5".into(),
            mtu: None,
            enabled: false,
        }],
    )
    .unwrap();
    db.set(".interfaces.interface[name=eth2].mtu", "1").unwrap(); // not watched
    assert_eq!(
        *seen.lock().unwrap(),
        [
            "c .interfaces.interface[name=eth5]",
            "c .interfaces.interface[name=eth5].enabled = false",
            "c .interfaces.interface[name=eth5].name = eth5"
        ]
    );
    let names: Vec<String> = db
        .read::<Vec<Interface>>(".interfaces.interface")
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    assert_eq!(names, ["eth10", "eth2", "eth5"], "byte order of the keys");
}

#[test]
fn a_list_that_the_system_orders_is_a_sorted_mapping() {
    // RFC 7950 §7.7.7: the system decides the order. ydb uses the byte order of the keys.
    let mut db = Ydb::new("s");
    db.define_list(".interfaces.interface", &["name"], false)
        .unwrap();
    for n in ["eth2", "eth10", "eth1"] {
        db.set(&format!(".interfaces.interface[name={n}].mtu"), "1500")
            .unwrap();
    }
    let list = db.root().at(".interfaces.interface").unwrap();
    assert_eq!(list.kind(), ydb::Kind::Map);
    let order: Vec<String> = db
        .query(".interfaces.interface[].name")
        .unwrap()
        .iter()
        .map(|(_, n)| n.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(order, ["eth1", "eth10", "eth2"]);
}

#[test]
fn a_user_ordered_list_is_an_ordered_mapping() {
    let mut db = Ydb::new("u");
    db.define_list(".acl.rule", &["seq"], true).unwrap();
    db.set(".acl.rule[seq=1].action", "permit").unwrap();
    assert_eq!(db.root().at(".acl.rule").unwrap().kind(), ydb::Kind::OMap);
}

/// The time of one write of a list of `n` entries that the system orders.
fn list_write_time(n: usize) -> std::time::Duration {
    let mut yaml = String::from("interfaces:\n  interface:\n");
    for i in 0..n {
        yaml.push_str(&format!("    - name: if{i}\n      mtu: 1500\n"));
    }
    let mut db = Ydb::new("big");
    db.define_list(".interfaces.interface", &["name"], false)
        .unwrap();
    let start = std::time::Instant::now();
    db.write(&yaml).unwrap();
    start.elapsed()
}

#[test]
fn the_write_of_a_list_grows_with_the_number_of_entries_not_with_its_square() {
    let small = list_write_time(1_000);
    let large = list_write_time(4_000);
    // 4 times the entries: about 4 times the time. The square gives about 16 times.
    let ratio = large.as_secs_f64() / small.as_secs_f64();
    assert!(
        ratio < 8.0,
        "{small:?} for 1,000 entries, {large:?} for 4,000"
    );
}

#[test]
fn user_ordered_list() {
    let mut db = Ydb::new("u");
    db.define_list(".acl.rule", &["seq"], true).unwrap();
    for s in ["30", "10", "20"] {
        db.set(&format!(".acl.rule[seq={s}].action"), "permit")
            .unwrap();
    }
    let order: Vec<String> = db
        .query(".acl.rule[].seq")
        .unwrap()
        .iter()
        .map(|(_, n)| n.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(order, ["30", "10", "20"]);
    assert!(
        db.define_list(".acl.rule", &["other"], false).is_err(),
        "keys of a non-empty list cannot change"
    );
}

// One handle, `!ydb!`, has the delete marker and the tags of the node types.
#[test]
fn one_handle_has_the_delete_marker_and_the_node_types() {
    // without a %TAG directive
    let mut db = Ydb::new("one");
    db.write("if: !ydb!list:name\n  - {name: e0, mtu: !ydb!uint16 1500}\n  - {name: e1}\n")
        .unwrap();
    assert_eq!(db.get("/if[name=e0]/mtu").as_deref(), Some("1500"));
    db.write("if:\n  e1: !ydb!delete\n").unwrap();
    assert_eq!(db.get("/if[name=e1]/name"), None);
    // the output declares the handle one time, and a tool can read it back
    let out = db.dump("/").unwrap();
    assert!(
        out.starts_with("%TAG !ydb! tag:github.com/neoul/ydb-rs/\n---\n"),
        "{out}"
    );
    assert!(out.contains("if: !ydb!list:name"), "{out}");
    // one %TAG directive is enough for the two sorts of tag
    let mut again = Ydb::new("again");
    again.write(&out).unwrap();
    again
        .write("%TAG !ydb! tag:github.com/neoul/ydb-rs/\n---\nif: !ydb!list:name\n  e0: !ydb!delete\n  e2: {}\n")
        .unwrap();
    assert_eq!(again.get("/if[name=e0]/mtu"), None);
    assert_eq!(again.get("/if[name=e2]/name").as_deref(), Some("e2"));
}

#[test]
fn the_handle_yang_and_the_libydb_prefix_have_no_meaning() {
    // a handle that the text does not declare is an error of YAML
    let mut db = Ydb::new("old");
    assert!(matches!(
        db.write("if: !yang!list:name\n  - {name: e0}\n"),
        Err(Error::Yaml(_))
    ));
    // the tag of libydb is a tag without meaning: it deletes nothing
    db.write("a: 1\nb: 1\n").unwrap();
    db.write(
        "a: !<tag:github.com/neoul/libydb/delete>\nb: !<tag:github.com/neoul/ydb-rs/delete>\n",
    )
    .unwrap();
    assert!(db.dump("/").unwrap().contains("a:"));
    assert!(!db.dump("/").unwrap().contains("b:"));
    // the handle `!ydb!` is always that of ydb, also if the text gives it another prefix
    db.write("%TAG !ydb! tag:example.com/other/\n---\na: !ydb!delete\n")
        .unwrap();
    assert!(!db.dump("/").unwrap().contains("a:"));
    // a type tag with a wrong value is still refused
    assert!(db.write("n: !ydb!uint8 300\n").is_err());
}
