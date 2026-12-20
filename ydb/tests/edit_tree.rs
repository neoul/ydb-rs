//! The edit tree: the NETCONF `<config>` with `operation` attributes, and its list of
//! `Edit` (docs/edit-tree-design.md, RFC 6241 §7.2, RFC 7952 §1).

use std::path::{Path, PathBuf};
use ydb::{Error, Node, SchemaSet, Ydb};

const IFS: &str = r#"module ifs {
  yang-version 1.1;
  namespace "urn:ifs";
  prefix i;
  identity kind;
  identity eth { base kind; }
  container interfaces {
    list interface {
      key name;
      leaf name { type string; }
      leaf enabled { type boolean; }
      leaf description { type string; }
      leaf mtu { type uint16; }
      leaf-list alias { type string; }
      list address { key ip; leaf ip { type string; } leaf len { type uint8; } }
    }
    list typed { key kind; leaf kind { type identityref { base kind; } } leaf v { type string; } }
  }
}
"#;

const ANN: &str = r#"module ann {
  yang-version 1.1;
  namespace "urn:ann";
  prefix a;
  import ietf-yang-metadata { prefix md; }
  md:annotation last-modified { type string; }
}
"#;

const NC: &str = "urn:ietf:params:xml:ns:netconf:base:1.0";
const OP: &str = "ietf-netconf:operation";

fn dir(test: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ydb-edit-tree-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("ifs.yang"), IFS).unwrap();
    std::fs::write(d.join("ann.yang"), ANN).unwrap();
    d
}

fn standard() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/yang")
}

fn schema(test: &str) -> SchemaSet {
    let d = dir(test);
    let mut s = SchemaSet::new();
    s.add_search_path(standard());
    s.load_file(d.join("ifs.yang")).unwrap();
    s.load_file(d.join("ann.yang")).unwrap();
    s
}

/// `body` inside `<interfaces>`, with the prefixes `nc`, `a` and `yang` declared.
fn config(body: &str) -> String {
    format!(
        r#"<interfaces xmlns="urn:ifs" xmlns:nc="{NC}" xmlns:a="urn:ann" xmlns:yang="urn:ietf:params:xml:ns:yang:1">{body}</interfaces>"#
    )
}

fn op_of(meta: Option<&Node>) -> Option<&str> {
    meta?.get(OP)?.as_str()
}

#[test]
fn operation_on_a_container_an_entry_a_leaf_and_a_leaf_list_value() {
    let s = schema("places");
    let xml = format!(
        r#"<interfaces xmlns="urn:ifs" xmlns:nc="{NC}" nc:operation="merge">
          <interface nc:operation="replace"><name>eth0</name>
            <description nc:operation="delete"/>
            <alias>a</alias><alias nc:operation="remove">b</alias>
          </interface>
        </interfaces>"#
    );
    let tree = s.edit_tree_from_xml(&xml).unwrap();
    let ifs = tree.get("interfaces").unwrap();
    assert_eq!(op_of(ifs.get("@")), Some("merge"));
    let entry = ifs.get("interface").unwrap().get_index(0).unwrap();
    assert_eq!(op_of(entry.get("@")), Some("replace"));
    assert_eq!(op_of(entry.get("@description")), Some("delete"));
    let alias = entry.get("@alias").unwrap();
    assert_eq!(op_of(alias.get_index(0)), None);
    assert_eq!(op_of(alias.get_index(1)), Some("remove"));
}

#[test]
fn an_element_without_operation_has_no_annotation() {
    let s = schema("plain");
    let tree = s
        .edit_tree_from_xml(&config("<interface><name>eth0</name></interface>"))
        .unwrap();
    let entry = tree.at("/interfaces/interface/0").unwrap();
    assert!(entry.get("@").is_none(), "{}", tree.to_yaml());
}

#[test]
fn a_bad_operation_value_is_a_bad_attribute() {
    let s = schema("bad-value");
    let xml = config(r#"<interface nc:operation="move"><name>eth0</name></interface>"#);
    let e = s.edit_tree_from_xml(&xml).unwrap_err();
    assert!(matches!(e, Error::BadAttribute(_)), "{e:?}");
}

#[test]
fn another_netconf_attribute_is_an_unknown_attribute() {
    let s = schema("other-attr");
    let xml = config(r#"<interface nc:foo="x"><name>eth0</name></interface>"#);
    let e = s.edit_tree_from_xml(&xml).unwrap_err();
    assert!(matches!(e, Error::UnknownAttribute(_)), "{e:?}");
}

#[test]
fn insert_is_not_supported() {
    let s = schema("insert");
    for attr in [
        r#"yang:insert="first""#,
        r#"yang:key="[name='a']""#,
        r#"yang:value="a""#,
    ] {
        let xml = config(&format!("<interface {attr}><name>eth0</name></interface>"));
        let e = s.edit_tree_from_xml(&xml).unwrap_err();
        assert!(
            matches!(&e, Error::UnknownAttribute(m) if m.contains("`insert` is not supported")),
            "{attr}: {e:?}"
        );
    }
}

#[test]
fn another_annotation_stays_beside_the_operation() {
    let s = schema("both");
    let xml = config(
        r#"<interface><name>eth0</name><description nc:operation="merge" a:last-modified="t1">d</description></interface>"#,
    );
    let tree = s.edit_tree_from_xml(&xml).unwrap();
    let meta = tree.at("/interfaces/interface/0/@description").unwrap();
    assert_eq!(op_of(Some(meta)), Some("merge"));
    assert_eq!(
        meta.get("ann:last-modified").and_then(Node::as_str),
        Some("t1")
    );
}

#[test]
fn from_xml_and_decode_xml_still_refuse_operation() {
    let s = schema("refuse");
    let xml = config(r#"<interface nc:operation="merge"><name>eth0</name></interface>"#);
    assert!(s.from_xml(&xml, &ydb::Path::root()).is_err());
    let d = dir("refuse");
    let mut db = Ydb::new("t");
    db.add_yang_path(standard());
    db.add_yang_path(&d);
    db.load_yang(d.join("ifs.yang")).unwrap();
    assert!(db.decode_xml("/", &xml).is_err());
}
