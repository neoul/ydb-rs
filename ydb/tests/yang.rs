//! YANG-style data: keyed lists, leaf-lists, typed leaves, key predicates.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use ydb::{Error, LeafType, Ydb};

const IETF_INTERFACES: &str = r#"
interfaces:
  interface: !yang!list:name
    - name: eth10
      type: ethernetCsmacd
      enabled: !yang!boolean true
      mtu: !yang!uint16 1500
    - name: eth2
      enabled: !yang!boolean false
  dns: !yang!leaf-list [1.1.1.1, 8.8.8.8, 1.1.1.1]
routing:
  route: !yang!list:prefix;next-hop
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
            ".interfaces.interface[name=eth2]",
            ".interfaces.interface[name=eth10]"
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
        Some("!yang!list:name")
    );
}

#[test]
fn keys_and_types_are_enforced() {
    let mut db = db();
    let v = |r: ydb::Result<usize>| matches!(r, Err(Error::Validation(_)));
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
        db.write("x: !yang!list:id\n  - {other: 1}\n").is_err(),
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
        Some("!yang!uint16")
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
    assert!(yaml.starts_with("%TAG !yang! "));
    assert!(
        yaml.contains("interface: !yang!list:name\n    - name: eth2\n"),
        "{yaml}"
    );
    assert!(
        yaml.contains("    - name: eth10\n      enabled: !yang!boolean true\n"),
        "keys first: {yaml}"
    );
    // Round trip through YAML keeps everything, including order and types.
    let mut copy = Ydb::new("copy");
    copy.write(&yaml).unwrap();
    assert_eq!(copy.root(), db.root());
    // RFC 7951 JSON: lists are arrays, typed leaves have JSON types.
    let j = db.to_json(".interfaces").unwrap();
    assert_eq!(j["interface"][1]["name"], "eth10");
    assert_eq!(j["interface"][1]["mtu"], 1500);
    assert_eq!(j["interface"][1]["enabled"], true);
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
        ifs[1],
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
    assert_eq!(names, ["eth2", "eth5", "eth10"], "natural key order");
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

#[test]
fn lists_over_ipc() {
    let addr = format!("uss://ydb-yang-test-{}", std::process::id());
    let mut p = Ydb::new("p");
    p.set_id("p");
    p.write(IETF_INTERFACES).unwrap();
    p.connect(&addr, "pub").unwrap();
    let mut s = Ydb::new("s");
    s.set_id("s");
    s.connect(&addr, "sub:w").unwrap();
    let mut r = Ydb::new("r");
    r.set_id("r");
    r.connect(&addr, "sub").unwrap();
    let pump = |dbs: &mut [&mut Ydb], done: &dyn Fn(&mut [&mut Ydb]) -> bool| {
        let t = Instant::now();
        while !done(dbs) {
            assert!(t.elapsed() < Duration::from_secs(5));
            for d in dbs.iter_mut() {
                d.serve(Some(Duration::from_millis(5))).unwrap();
            }
        }
    };
    pump(&mut [&mut p, &mut s, &mut r], &|d| {
        d[2].root()
            .at(".routing.route")
            .is_some_and(|n| n.len() == 2)
    });
    assert_eq!(
        r.root(),
        p.root(),
        "the whole tree, tags and order included, is replicated"
    );

    s.set(".interfaces.interface[name=eth2].mtu", "1400")
        .unwrap();
    s.remove(".routing.route[prefix=10.0.0.0/8][next-hop=192.0.2.1]")
        .unwrap();
    s.write_path(".interfaces.dns[+] = 9.9.9.9").unwrap();
    pump(&mut [&mut p, &mut s, &mut r], &|d| {
        d[2].root().at(".interfaces.dns[.=9.9.9.9]").is_some()
    });
    assert_eq!(r.root(), s.root());
    assert_eq!(
        r.root()
            .at(".interfaces.interface[name=eth2].mtu")
            .unwrap()
            .origin(),
        Some("s")
    );

    // Whisper to the owner of an entry field.
    r.whisper_write(".interfaces.interface[name=eth2].mtu = 1300")
        .unwrap();
    pump(&mut [&mut p, &mut s, &mut r], &|d| {
        d.iter().all(|x| {
            x.root()
                .at(".interfaces.interface[name=eth2].mtu")
                .and_then(|n| n.as_str())
                == Some("1300")
        })
    });
}
