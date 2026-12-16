//! Metadata annotations (RFC 7952): `md:annotation` in a schema (§3) and the
//! annotations of data nodes, written as in the JSON encoding (§5.2): `@` in a
//! container or list entry, `@name` beside a leaf or leaf-list. An annotation is kept
//! beside the node it annotates, is not data, and a change of it alone is not a change.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use ydb::{Node, SchemaSet, Ydb};

const ANN: &str = r#"module ann {
  yang-version 1.1;
  namespace "urn:ann";
  prefix a;
  import ietf-yang-metadata { prefix md; }
  feature counted;
  md:annotation last-modified { type string; description "When."; }
  md:annotation count { if-feature counted; type uint8; }
}
"#;

const DATA: &str = r#"module d {
  yang-version 1.1;
  namespace "urn:d";
  prefix d;
  container c {
    leaf x { type string; }
    leaf-list ll { type string; }
    list l { key k; leaf k { type string; } leaf v { type string; } }
  }
}
"#;

fn dir(test: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ydb-ann-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("ann.yang"), ANN).unwrap();
    std::fs::write(d.join("d.yang"), DATA).unwrap();
    d
}

fn standard() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/yang")
}

fn db(test: &str) -> Ydb {
    let d = dir(test);
    let mut db = Ydb::new("t");
    db.add_yang_path(standard());
    db.add_yang_path(&d);
    db.load_yang(d.join("ann.yang")).unwrap();
    db.load_yang(d.join("d.yang")).unwrap();
    db
}

const WRITTEN: &str = "c:\n  \"@\": {ann:last-modified: t0}\n  x: one\n  \"@x\": {ann:last-modified: t1, ann:count: 3}\n  ll: [p, q]\n  \"@ll\": [null, {ann:count: 7}]\n  l:\n    - {\"@\": {ann:last-modified: t2}, k: a, v: b}\n";

fn meta(db: &mut Ydb, path: &str, name: &str) -> Option<String> {
    db.node(path)?.metadata(name).map(str::to_owned)
}

#[test]
fn the_schema_lists_its_annotations() {
    let d = dir("list");
    let mut s = SchemaSet::new();
    s.add_search_path(standard());
    s.load_file(d.join("ann.yang")).unwrap();
    let names: Vec<String> = s
        .annotations()
        .iter()
        .map(|a| format!("{}:{}", a.module, a.name))
        .collect();
    assert_eq!(names, ["ann:count", "ann:last-modified"]);
    let count = s.annotations().iter().find(|a| a.name == "count").unwrap();
    assert_eq!(count.ty.base, ydb::LeafType::Uint8);
}

#[test]
fn an_annotation_whose_feature_is_off_is_not_in_the_schema() {
    let d = dir("feature");
    let mut s = SchemaSet::new();
    s.add_search_path(standard());
    s.load_file(d.join("ann.yang")).unwrap();
    s.set_features("ann", &[]).unwrap();
    let names: Vec<&str> = s.annotations().iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["last-modified"]);
}

#[test]
fn annotations_are_kept_beside_the_nodes_and_not_as_data() {
    let mut db = db("kept");
    db.write(WRITTEN).unwrap();
    assert_eq!(
        meta(&mut db, "/c", "ann:last-modified").as_deref(),
        Some("t0")
    );
    assert_eq!(meta(&mut db, "/c/x", "ann:count").as_deref(), Some("3"));
    assert_eq!(meta(&mut db, ".c.ll[1]", "ann:count").as_deref(), Some("7"));
    assert_eq!(meta(&mut db, ".c.ll[0]", "ann:count"), None);
    assert_eq!(
        meta(&mut db, ".c.l[k=a]", "ann:last-modified").as_deref(),
        Some("t2")
    );
    assert!(db.node("/c").unwrap().get("@").is_none());
    assert!(db.node("/c").unwrap().get("@x").is_none());
    assert!(db.validate().is_empty(), "{:?}", db.validate());
}

#[test]
fn the_annotations_are_output_only_on_request() {
    let mut db = db("dump");
    db.write(WRITTEN).unwrap();
    let plain = db.dump("/").unwrap();
    assert!(!plain.contains('@'), "{plain}");
    let with = db.dump_with_metadata("/").unwrap();
    assert!(with.contains("ann:last-modified"), "{with}");
    // What is output can be written again and gives the same annotations.
    let mut again = self::db("dump-again");
    again.write(&with).unwrap();
    assert_eq!(again.dump_with_metadata("/"), Some(with));
}

#[test]
fn an_annotation_that_the_schema_does_not_define_is_refused() {
    for yaml in [
        "c:\n  \"@\": {ann:nope: v}\n",
        "c:\n  \"@\": {last-modified: v}\n",
        "c:\n  x: one\n  \"@x\": {other:last-modified: v}\n",
    ] {
        let mut db = db("unknown");
        assert!(db.write(yaml).is_err(), "{yaml}");
    }
}

#[test]
fn an_annotation_with_a_wrong_value_or_shape_is_refused() {
    for yaml in [
        "c:\n  x: one\n  \"@x\": {ann:count: 500}\n",
        "c:\n  \"@\": t0\n",
        "c:\n  \"@nothere\": {ann:count: 1}\n",
        "c:\n  ll: [p]\n  \"@ll\": {ann:count: 1}\n",
    ] {
        let mut db = db("wrong");
        assert!(db.write(yaml).is_err(), "{yaml}");
    }
}

#[test]
fn a_later_write_adds_or_replaces_annotations() {
    let mut db = db("merge");
    db.write(WRITTEN).unwrap();
    db.write("c:\n  x: one\n  \"@x\": {ann:last-modified: t9}\n")
        .unwrap();
    assert_eq!(
        meta(&mut db, "/c/x", "ann:last-modified").as_deref(),
        Some("t9")
    );
    assert_eq!(meta(&mut db, "/c/x", "ann:count").as_deref(), Some("3"));
    db.write("c:\n  ll: [q]\n  \"@ll\": [{ann:count: 8}]\n")
        .unwrap();
    assert_eq!(meta(&mut db, ".c.ll[1]", "ann:count").as_deref(), Some("8"));
}

#[test]
fn a_change_of_an_annotation_alone_is_not_a_change() {
    let mut db = db("change");
    db.write(WRITTEN).unwrap();
    let seen = Arc::new(Mutex::new(0));
    let s = seen.clone();
    db.on_write("/c", move |_, _| *s.lock().unwrap() += 1)
        .unwrap();
    db.write("c:\n  x: one\n  \"@x\": {ann:last-modified: t5}\n")
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), 0, "only an annotation changed");
    db.write("c:\n  x: two\n").unwrap();
    assert_eq!(*seen.lock().unwrap(), 1);
}

#[test]
fn without_a_schema_an_at_key_is_data() {
    let mut db = Ydb::new("plain");
    db.write("c:\n  \"@x\": {a: b}\n").unwrap();
    assert!(db.node("/c").unwrap().get("@x").is_some());
    assert_eq!(Node::from_yaml("a: 1").unwrap().metadata("x:y"), None);
}

// -- JSON encoding (RFC 7952 §5.2) ---------------------------------------------------

#[test]
fn the_json_has_the_annotations_only_on_request() {
    let mut db = db("json-out");
    db.write(WRITTEN).unwrap();
    let plain = db.encode_json("/").unwrap().to_string();
    assert!(!plain.contains('@'), "{plain}");
    let j = db.encode_json_with_metadata("/").unwrap();
    let c = &j["d:c"];
    assert_eq!(c["@"]["ann:last-modified"], "t0");
    assert_eq!(
        c["@x"]["ann:count"], 3,
        "a uint8 is a JSON number (RFC 7951 §6.1)"
    );
    assert_eq!(c["@ll"][0], serde_json::Value::Null);
    assert_eq!(c["@ll"][1]["ann:count"], 7);
    assert_eq!(c["l"][0]["@"]["ann:last-modified"], "t2");
}

#[test]
fn json_with_annotations_is_read_back() {
    let mut db = db("json-in");
    db.write(WRITTEN).unwrap();
    let j = db.encode_json_with_metadata("/").unwrap();
    let mut again = self::db("json-in-again");
    again.decode_json("/", &j).unwrap();
    assert_eq!(again.dump_with_metadata("/"), db.dump_with_metadata("/"));
}

#[test]
fn json_with_a_wrong_annotation_is_refused() {
    for j in [
        serde_json::json!({"d:c": {"x": "one", "@x": {"ann:count": "3"}}}),
        serde_json::json!({"d:c": {"x": "one", "@x": {"ann:nope": 1}}}),
        serde_json::json!({"d:c": {"@": {"ann:count": 300}}}),
        serde_json::json!({"d:c": {"@nothere": {"ann:count": 1}}}),
    ] {
        let mut db = db("json-bad");
        assert!(db.decode_json("/", &j).is_err(), "{j}");
    }
}
