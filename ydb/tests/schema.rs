//! Data checked against real YANG modules (ietf-interfaces, ietf-ip, iana-if-type)
//! and a module that exercises the rest of the language.

use ydb::{Error, Ydb};

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/yang");

fn db() -> Ydb {
    let mut db = Ydb::new("schema");
    db.add_yang_path(DIR);
    assert_eq!(
        db.load_yang(format!("{DIR}/ietf-ip@2018-02-22.yang"))
            .unwrap(),
        "ietf-ip"
    );
    db.load_yang_module("iana-if-type").unwrap();
    db.load_yang(format!("{DIR}/example-system.yang")).unwrap();
    assert!(
        db.schema().unwrap().warnings().is_empty(),
        "{:?}",
        db.schema().unwrap().warnings()
    );
    db
}

fn invalid<T: std::fmt::Debug>(r: ydb::Result<T>) -> String {
    match r {
        Err(Error::Validation(m)) => m,
        Err(Error::Constraint(i)) => i.to_string(),
        other => panic!("expected a validation error, got {other:?}"),
    }
}

const INTERFACES: &str = r#"
interfaces:
  interface:
    - name: eth0
      type: iana-if-type:ethernetCsmacd
      enabled: true
      vlan: 10
      ietf-ip:ipv4:
        mtu: 1500
        address:
          - ip: 192.0.2.1
            prefix-length: 24
    - name: lo
      type: iana-if-type:softwareLoopback
"#;

#[test]
fn ietf_interfaces_and_ip() {
    let mut db = db();
    db.write(INTERFACES).unwrap();
    // Lists become keyed without any tag in the input.
    assert_eq!(
        db.get("/interfaces/interface[name=eth0]/ipv4/address[ip=192.0.2.1]/prefix-length")
            .as_deref(),
        Some("24")
    );
    assert_eq!(
        db.get(".interfaces.interface[name=lo].type").as_deref(),
        Some("iana-if-type:softwareLoopback")
    );
    // Writes merge by key, as the schema says.
    db.write("interfaces:\n  interface:\n    - {name: eth0, description: uplink}\n")
        .unwrap();
    assert_eq!(
        db.get(".interfaces.interface[name=eth0].vlan").as_deref(),
        Some("10")
    );
    // A path write creates the list entry with its key.
    db.set(
        "/interfaces/interface[name=eth1]/type",
        "iana-if-type:ethernetCsmacd",
    )
    .unwrap();
    assert_eq!(db.root().at(".interfaces.interface").unwrap().len(), 3);

    // Type checks from the modules.
    assert!(
        invalid(db.set(".interfaces.interface[name=eth0].type", "iana-if-type:nope"))
            .contains("not a known identity")
    );
    assert!(invalid(db.set(
        ".interfaces.interface[name=eth0].type",
        "ietf-interfaces:interface-type"
    ))
    .contains("not derived"));
    assert!(
        invalid(db.set(".interfaces.interface[name=eth0].vlan", "5000"))
            .contains("outside range 1..4094")
    );
    assert!(
        invalid(db.set(".interfaces.interface[name=eth0].ipv4.mtu", "60"))
            .contains("outside range")
    );
    assert!(invalid(db.set(
        ".interfaces.interface[name=eth0].ipv4.address[ip=192.0.2.300].prefix-length",
        "8"
    ))
    .contains("ipv4-address-no-zone"));
    assert!(invalid(db.set(".interfaces.interface[name=eth0].enabled", "yes")).contains("boolean"));
    assert!(
        invalid(db.set(".interfaces.interface[name=eth0].speed-x", "1")).contains("not defined")
    );
    assert!(invalid(db.write("nothing-like-this: 1\n")).contains("not defined"));
    // A document with one bad node changes nothing.
    assert!(db.write("interfaces:\n  interface:\n    - {name: new, type: iana-if-type:ethernetCsmacd}\n    - {name: bad, vlan: 0}\n").is_err());
    assert!(db.node(".interfaces.interface[name=new]").is_none());
    // Defaults.
    assert_eq!(
        db.get(".interfaces.interface[name=eth0].ipv4.enabled")
            .as_deref(),
        Some("true")
    );
    assert_eq!(
        db.get(".interfaces.interface[name=nope].enabled"),
        None,
        "no parent, no default"
    );
    // RFC 7951-style JSON keeps the module-qualified member names as written.
    assert_eq!(
        db.to_json(".interfaces.interface[name=eth0]").unwrap()["ietf-ip:ipv4"]["mtu"],
        "1500"
    );
}

#[test]
fn language_features() {
    let mut db = db();
    db.write(INTERFACES).unwrap();
    db.write(
        r#"
system:
  hostname: router-1
  mode: manual
  flags: debug trace
  ratio: 0.25
  timeout: never
  mgmt-if: eth0
  ssh:
    address: 192.0.2.10
  server:
    - {name: a, ip: 192.0.2.1, port: 443, certificate: x}
  dns: [192.0.2.53]
"#,
    )
    .unwrap();
    assert!(invalid(db.set(".system.hostname", "-bad")).contains("pattern"));
    assert!(invalid(db.set(".system.hostname", "a".repeat(64))).contains("length"));
    assert!(
        invalid(db.set(".system.cpu-alarm", "60")).contains("0..50"),
        "typedef chain narrows the range"
    );
    assert!(invalid(db.set(".system.mode", "off")).contains("auto, manual"));
    assert!(invalid(db.set(".system.flags", "debug verbose")).contains("not a bit"));
    assert!(invalid(db.set(".system.ratio", "0.125")).contains("fraction digits"));
    assert!(db.set(".system.timeout", "300").is_ok());
    assert!(invalid(db.set(".system.timeout", "later")).contains("union"));
    assert!(invalid(db.set(".system.server[name=a].proto", "sys:http")).contains("identity"));
    assert!(db
        .set(".system.server[name=a].proto", "example-system:udp")
        .is_ok());
    // Defaults, including a refined one and a typedef default.
    assert_eq!(db.get(".system.cpu-alarm").as_deref(), Some("40"));
    assert_eq!(
        db.get(".system.ssh.port").as_deref(),
        Some("2222"),
        "refine default"
    );
    assert_eq!(
        db.get(".system.server[name=a].proto").as_deref(),
        Some("example-system:udp")
    );
    assert_eq!(
        db.read::<u16>(".system.ssh.port").ok(),
        None,
        "read() sees stored data only"
    );

    // Whole-tree validation.
    assert_eq!(db.validate(), vec![], "valid so far");
    db.write("system:\n  server:\n    - {name: b, ip: 192.0.2.1, port: 443, insecure: }\n    - {name: c, certificate: y, insecure: }\n").unwrap();
    db.set(".system.mgmt-if", "eth7").unwrap();
    db.write("system:\n  dns: [192.0.2.54, 192.0.2.55]\n")
        .unwrap();
    db.remove(".system.ssh.address").unwrap();
    let issues: Vec<String> = db.validate().iter().map(|i| i.to_string()).collect();
    let has = |s: &str| issues.iter().any(|i| i.contains(s));
    assert!(
        has("unique (ip port) = (192.0.2.1 443) is repeated"),
        "{issues:#?}"
    );
    assert!(
        has("choice `transport` has data from several cases"),
        "{issues:#?}"
    );
    assert!(has("leafref `eth7` has no target"), "{issues:#?}");
    assert!(has("3 values; max-elements is 2"), "{issues:#?}");
    assert!(
        has(".system.ssh.address: mandatory leaf is missing"),
        "{issues:#?}"
    );
    assert!(!has("uptime"), "state data is not required: {issues:#?}");
    db.remove(".system.server[]").unwrap();
    assert!(db
        .validate()
        .iter()
        .any(|i| i.message.contains("min-elements is 1")));
}

#[test]
fn tree_and_lenient_mode() {
    let mut db = db();
    let tree = db.schema().unwrap().tree();
    assert!(
        tree.contains("module: ietf-interfaces\n  +--rw interfaces\n"),
        "{tree}"
    );
    assert!(tree.contains("+--rw interface* [name]"));
    assert!(
        tree.contains("+--rw ipv4!"),
        "augment from ietf-ip and presence"
    );
    assert!(tree.contains("+--rw vlan?"), "augment from example-system");
    assert!(tree.contains("+--rw (transport)"), "{tree}");
    assert!(tree.contains("+--ro uptime"));
    // Lenient: unknown data is kept, known data is still checked.
    db.set_strict(false);
    db.write("scratch:\n  anything: [1, 2]\n").unwrap();
    assert!(db.set(".system.mode", "off").is_err());
    assert!(db.validate().is_empty());
}
