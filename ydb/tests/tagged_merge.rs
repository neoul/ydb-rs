//! A tree without a schema merges data with `!yang!` tags as a tree with a schema does
//! (docs/local-data-design.md). A peer keeps its local data in such a tree.

use ydb::{Node, Ydb};

const TAGS: &str = "%TAG !yang! tag:github.com/neoul/ydb-rs/yang/\n---\n";

fn node(yaml: &str) -> Node {
    Node::from_yaml(&format!("{TAGS}{yaml}")).unwrap()
}

fn json(db: &Ydb) -> String {
    db.root().to_json().to_string()
}

#[test]
fn entries_of_a_tagged_list_merge_by_key() {
    let mut db = Ydb::new("local");
    db.put(
        "/",
        node("ifs:\n  if: !yang!list:name\n    - {name: e0, mtu: 1500}\n"),
    )
    .unwrap();
    db.put(
        "/ifs",
        node("if: !yang!list:name\n  - {name: e0, up: true}\n  - {name: e1}\n"),
    )
    .unwrap();
    assert_eq!(
        json(&db),
        r#"{"ifs":{"if":[{"mtu":"1500","name":"e0","up":"true"},{"name":"e1"}]}}"#
    );
}

#[test]
fn a_list_in_a_list_merges_by_its_own_key() {
    let mut db = Ydb::new("local");
    let first = "if: !yang!list:name\n  - name: e0\n    addr: !yang!list:ip\n      - {ip: 1.1.1.1, len: 8}\n";
    db.put("/", node(first)).unwrap();
    let more = "if: !yang!list:name\n  - name: e0\n    addr: !yang!list:ip\n      - {ip: 1.1.1.1, len: 24}\n      - {ip: 2.2.2.2}\n";
    db.put("/", node(more)).unwrap();
    assert_eq!(
        json(&db),
        r#"{"if":[{"addr":[{"ip":"1.1.1.1","len":"24"},{"ip":"2.2.2.2"}],"name":"e0"}]}"#
    );
}

#[test]
fn a_path_with_a_predicate_names_the_entry_and_makes_a_missing_list() {
    let mut db = Ydb::new("local");
    db.put(
        "/",
        node("ifs:\n  if: !yang!list:name\n    - {name: e0, mtu: 1500}\n"),
    )
    .unwrap();
    db.put("/ifs/if[name=e0]/mtu", Node::scalar("9000"))
        .unwrap();
    db.put("/ifs/if[name=e1]", node("mtu: 100\n")).unwrap();
    db.put("/other/l[k=a]/v", Node::scalar("1")).unwrap();
    assert_eq!(
        json(&db),
        r#"{"ifs":{"if":[{"mtu":"9000","name":"e0"},{"mtu":"100","name":"e1"}]},"other":{"l":[{"k":"a","v":"1"}]}}"#
    );
    db.remove("/ifs/if[name=e1]").unwrap();
    assert_eq!(db.get("/ifs/if[name=e1]/mtu"), None);
    assert_eq!(db.get("/ifs/if[name=e0]/mtu").as_deref(), Some("9000"));
}

#[test]
fn a_path_with_a_module_name_finds_data_without_one() {
    let mut db = Ydb::new("local");
    db.put(
        "/",
        node("ifs:\n  if: !yang!list:name\n    - {name: e0, mtu: 1500}\n"),
    )
    .unwrap();
    db.put("/dev:ifs/if[name=e0]/mtu", Node::scalar("9000"))
        .unwrap();
    assert_eq!(json(&db), r#"{"ifs":{"if":[{"mtu":"9000","name":"e0"}]}}"#);
}

#[test]
fn a_tagged_leaf_list_holds_a_value_one_time() {
    let mut db = Ydb::new("local");
    db.put("/", node("tag: !yang!leaf-list [a]\n")).unwrap();
    db.put("/", node("tag: !yang!leaf-list [a, b]\n")).unwrap();
    assert_eq!(json(&db), r#"{"tag":["a","b"]}"#);
}

#[test]
fn a_list_without_a_tag_does_not_merge_by_key() {
    let mut db = Ydb::new("local");
    db.put("/", node("if:\n  - {name: e0, mtu: 1500}\n"))
        .unwrap();
    db.put("/", node("if:\n  - {name: e0, up: true}\n"))
        .unwrap();
    assert_ne!(
        json(&db),
        r#"{"if":[{"mtu":"1500","name":"e0","up":"true"}]}"#
    );
}
