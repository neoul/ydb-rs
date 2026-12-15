//! A write into a tree with a schema: the forms of a list entry in a path and in a value,
//! and what a refused write leaves.

use ydb::{SchemaSet, Ydb};

const BODY: &str = "container ifs {
  list if { key name; leaf name { type string { length \"1..4\"; } }
    leaf mtu { type uint16; }
    leaf peer { type leafref { path \"../mtu\"; } } }
  list route { key \"dst via\"; leaf dst { type uint8; } leaf via { type uint8; }
    leaf cost { type uint8; } } }";

fn db(test: &str) -> Ydb {
    let dir = std::env::temp_dir().join(format!("ydb-write-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("m.yang");
    let m = format!("module m {{ yang-version 1.1; namespace \"urn:m\"; prefix m;\n{BODY}\n}}");
    std::fs::write(&f, m).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap_or_else(|e| panic!("{e}"));
    std::fs::remove_dir_all(&dir).unwrap();
    let mut db = Ydb::new(test);
    db.set_schema(s);
    db
}

fn put(db: &mut Ydb, path: &str, yaml: &str) -> ydb::Result<usize> {
    db.put(path, ydb::Node::from_yaml(yaml).unwrap())
}

fn yaml(db: &mut Ydb) -> String {
    db.dump("/").unwrap_or_default()
}

// A list as a mapping: the name of each entry is the value of the key.

#[test]
fn the_key_of_an_entry_in_a_mapping_is_checked_as_the_key_leaf() {
    let mut d = db("map-key");
    put(&mut d, "/ifs", "{if: {e0: {mtu: 100}}}").unwrap();
    put(&mut d, "/ifs/if", "{e1: {mtu: 200}}").unwrap();
    assert_eq!(d.get("/ifs/if[name=e1]/mtu").as_deref(), Some("200"));
    let before = yaml(&mut d);
    for (path, value) in [
        ("/ifs", "{if: {much-too-long: {mtu: 100}}}"),
        ("/ifs/if", "{much-too-long: {mtu: 100}}"),
        ("/", "{ifs: {if: {much-too-long: {}}}}"),
    ] {
        let e = put(&mut d, path, value).unwrap_err().to_string();
        assert!(e.contains("much-too-long"), "{path}: {e}");
        assert_eq!(yaml(&mut d), before, "{path}");
    }
}

#[test]
fn the_key_leaf_in_an_entry_of_a_mapping_is_the_name_of_the_entry() {
    let mut d = db("map-name");
    put(&mut d, "/ifs", "{if: {e0: {name: e0, mtu: 100}}}").unwrap();
    assert_eq!(d.get("/ifs/if[name=e0]/mtu").as_deref(), Some("100"));
    let before = yaml(&mut d);
    let e = put(&mut d, "/ifs", "{if: {e1: {name: e2, mtu: 100}}}").unwrap_err();
    assert!(e.to_string().contains("e1"), "{e}");
    assert_eq!(yaml(&mut d), before);
}

// A leafref with a relative path, below an entry in each form of the path.

#[test]
fn a_relative_leafref_is_checked_below_each_form_of_an_entry() {
    for entry in ["/ifs/if[name=e0]", "/ifs/if/e0"] {
        let mut d = db("leafref");
        put(&mut d, &format!("{entry}/mtu"), "1500").unwrap();
        put(&mut d, &format!("{entry}/peer"), "1500").unwrap();
        let e = put(&mut d, &format!("{entry}/peer"), "much").unwrap_err();
        assert!(e.to_string().contains("much"), "{entry}: {e}");
        assert_eq!(d.get("/ifs/if[name=e0]/peer").as_deref(), Some("1500"));
    }
}

// A refused write changes nothing.

#[test]
fn a_refused_write_leaves_no_empty_list() {
    let mut d = db("shell");
    let empty = yaml(&mut d);
    for (path, value) in [
        ("/ifs/if[name=e0]/name", "e9"),
        ("/ifs/if[name=e0]/mtu", "much"),
        ("/ifs/route[dst=1][via=2]/dst", "3"),
        ("/ifs/if[name=e0]", "[1]"),
    ] {
        assert!(put(&mut d, path, value).is_err(), "{path}");
        assert_eq!(yaml(&mut d), empty, "{path}");
        assert!(d.node("/ifs").is_none(), "{path}");
    }
    put(&mut d, "/ifs/if[name=e0]/mtu", "1500").unwrap();
    assert_eq!(d.get("/ifs/if[name=e0]/mtu").as_deref(), Some("1500"));
}
