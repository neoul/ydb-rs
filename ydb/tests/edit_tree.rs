//! The edit tree: the NETCONF `<config>` with `operation` attributes, and its list of
//! `Edit` (docs/edit-tree-design.md, RFC 6241 §7.2, RFC 7952 §1).

use std::path::{Path, PathBuf};
use ydb::{EditOp, Error, Node, SchemaSet, Store, Yangdb, Ydb};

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
  container sys {
    container p { presence "on"; leaf x { type string; } }
    list l { key k; leaf k { type string; } leaf v { type string; } }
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

// --- edits_from_tree -----------------------------------------------------------------

/// An edit with its YAML parsed, so that the comparison does not depend on the text.
#[derive(Debug, PartialEq)]
struct E(EditOp, String, Option<Node>);

fn e(op: EditOp, path: &str, yaml: Option<&str>) -> E {
    E(
        op,
        path.to_owned(),
        yaml.map(|y| Node::from_yaml(y).unwrap()),
    )
}

fn edits(s: &SchemaSet, body: &str, default: EditOp) -> Vec<E> {
    let tree = s.edit_tree_from_xml(&config(body)).unwrap();
    s.edits_from_tree(&tree, default)
        .unwrap()
        .into_iter()
        .map(|x| {
            assert!(x.insert.is_none());
            E(x.op, x.path, x.yaml.map(|y| Node::from_yaml(&y).unwrap()))
        })
        .collect()
}

const EXAMPLE: &str = r#"<interface><name>eth0</name><enabled>false</enabled><description nc:operation="delete"/></interface><interface nc:operation="replace"><name>eth1</name><mtu>9000</mtu></interface>"#;

#[test]
fn the_example_of_the_design() {
    let s = schema("example");
    assert_eq!(
        edits(&s, EXAMPLE, EditOp::Merge),
        [
            e(
                EditOp::Merge,
                "/",
                Some("interfaces: {interface: [{name: eth0, enabled: \"false\"}]}")
            ),
            e(
                EditOp::Delete,
                "/interfaces/interface[name=eth0]/description",
                None
            ),
            e(
                EditOp::Replace,
                "/interfaces/interface[name=eth1]",
                Some("{name: eth1, mtu: \"9000\"}")
            ),
        ]
    );
}

#[test]
fn default_replace_gives_one_replace_at_the_root() {
    let s = schema("replace");
    let plain = "<interface><name>eth0</name><mtu>1500</mtu></interface>";
    assert_eq!(
        edits(&s, plain, EditOp::Replace),
        [e(
            EditOp::Replace,
            "/",
            Some("interfaces: {interface: [{name: eth0, mtu: \"1500\"}]}")
        )]
    );
    let got = edits(&s, EXAMPLE, EditOp::Replace);
    assert_eq!(got[0].0, EditOp::Replace);
    assert_eq!(got[0].1, "/");
    assert_eq!(got.len(), 3);
}

#[test]
fn an_empty_rest_with_merge_gives_no_root_edit() {
    let s = schema("empty-rest");
    let body = r#"<interface nc:operation="replace"><name>eth1</name></interface>"#;
    assert_eq!(
        edits(&s, body, EditOp::Merge),
        [e(
            EditOp::Replace,
            "/interfaces/interface[name=eth1]",
            Some("{name: eth1}")
        )]
    );
}

#[test]
fn a_point_in_a_nested_list_has_both_keys() {
    let s = schema("nested");
    let body = r#"<interface><name>eth0</name><address nc:operation="create"><ip>10.0.0.1</ip><len>24</len></address></interface>"#;
    let got = edits(&s, body, EditOp::Merge);
    assert_eq!(
        got.last().unwrap(),
        &e(
            EditOp::Create,
            "/interfaces/interface[name=eth0]/address[ip=10.0.0.1]",
            Some("{ip: 10.0.0.1, len: \"24\"}")
        )
    );
}

#[test]
fn a_point_on_a_leaf_list_value() {
    let s = schema("leaf-list");
    let body = r#"<interface><name>eth0</name><alias>a</alias><alias nc:operation="delete">b</alias></interface>"#;
    assert_eq!(
        edits(&s, body, EditOp::Merge),
        [
            e(
                EditOp::Merge,
                "/",
                Some("interfaces: {interface: [{name: eth0, alias: [a]}]}")
            ),
            e(
                EditOp::Delete,
                "/interfaces/interface[name=eth0]/alias[.=b]",
                None
            ),
        ]
    );
}

#[test]
fn other_annotations_stay_in_the_payload() {
    let s = schema("other-ann");
    let body = r#"<interface nc:operation="merge"><name>eth0</name><description a:last-modified="t1">d</description><mtu>1</mtu></interface>"#;
    assert_eq!(
        edits(&s, body, EditOp::Merge),
        [e(
            EditOp::Merge,
            "/interfaces/interface[name=eth0]",
            Some("{name: eth0, description: d, \"@description\": {ann:last-modified: t1}, mtu: \"1\"}")
        )]
    );
    // a leaf with only `operation` keeps no `@name`
    let body = r#"<interface><name>eth0</name><description nc:operation="replace">d</description></interface>"#;
    assert_eq!(
        edits(&s, body, EditOp::Merge)[1],
        e(
            EditOp::Replace,
            "/interfaces/interface[name=eth0]/description",
            Some("d")
        )
    );
}

#[test]
fn an_identityref_key_has_the_module_name() {
    let s = schema("idref");
    let body = r#"<typed xmlns:x="urn:ifs" nc:operation="remove"><kind>x:eth</kind></typed>"#;
    assert_eq!(
        edits(&s, body, EditOp::Merge),
        [e(EditOp::Remove, "/interfaces/typed[kind=ifs:eth]", None)]
    );
}

#[test]
fn the_edits_apply_to_a_yangdb() {
    let d = dir("apply");
    let mut db = Yangdb::new(move || {
        let mut s = SchemaSet::new();
        s.add_search_path(standard());
        s.load_file(d.join("ifs.yang")).unwrap();
        s
    });
    let start = "interfaces:\n  interface:\n    - {name: eth0, description: old, mtu: 1500}\n    - {name: eth1, mtu: 1500, description: x}\n";
    db.edit("a", Store::Running, "/", start).unwrap();
    let s = schema("apply-edits");
    let tree = s.edit_tree_from_xml(&config(EXAMPLE)).unwrap();
    let list = s.edits_from_tree(&tree, EditOp::Merge).unwrap();
    db.apply("a", Store::Running, &list).unwrap();
    // `Yangdb::get` gives the value of a leaf
    let leaf = |db: &mut Yangdb, p: &str| db.get(Store::Running, p);
    let eth0 = "/interfaces/interface[name=eth0]";
    let eth1 = "/interfaces/interface[name=eth1]";
    assert_eq!(
        leaf(&mut db, &format!("{eth0}/enabled")).as_deref(),
        Some("false")
    );
    assert_eq!(leaf(&mut db, &format!("{eth0}/description")), None);
    assert_eq!(
        leaf(&mut db, &format!("{eth0}/mtu")).as_deref(),
        Some("1500")
    );
    assert_eq!(
        leaf(&mut db, &format!("{eth1}/mtu")).as_deref(),
        Some("9000")
    );
    assert_eq!(leaf(&mut db, &format!("{eth1}/description")), None);
}

#[test]
fn a_bad_default_is_an_invalid_value() {
    let s = schema("bad-default");
    let tree = s.edit_tree_from_xml(&config(EXAMPLE)).unwrap();
    for op in [EditOp::Delete, EditOp::Create, EditOp::Remove] {
        assert!(
            matches!(s.edits_from_tree(&tree, op), Err(Error::InvalidValue(_))),
            "{op:?}"
        );
    }
}

#[test]
fn an_annotation_beside_operation_on_a_leaf_is_refused() {
    let s = schema("leaf-ann");
    for body in [
        r#"<interface><name>eth0</name><description nc:operation="merge" a:last-modified="t1">d</description></interface>"#,
        r#"<interface><name>eth0</name><alias nc:operation="create" a:last-modified="t1">a</alias></interface>"#,
    ] {
        let tree = s.edit_tree_from_xml(&config(body)).unwrap();
        let e = s.edits_from_tree(&tree, EditOp::Merge).unwrap_err();
        assert!(matches!(e, Error::InvalidValue(_)), "{e:?}");
    }
}

// --- the rules of `none` and of the refused points ----------------------------

#[test]
fn default_none_gives_a_none_edit_for_each_deepest_node() {
    let s = schema("none");
    assert_eq!(
        edits(&s, EXAMPLE, EditOp::None),
        [
            e(
                EditOp::None,
                "/interfaces/interface[name=eth0]/enabled",
                None
            ),
            e(
                EditOp::Delete,
                "/interfaces/interface[name=eth0]/description",
                None
            ),
            e(
                EditOp::Replace,
                "/interfaces/interface[name=eth1]",
                Some("{name: eth1, mtu: \"9000\"}")
            ),
        ]
    );
    // the keys do not count as children
    let body = r#"<interface><name>eth0</name><description nc:operation="delete"/></interface>"#;
    assert_eq!(
        edits(&s, body, EditOp::None),
        [
            e(EditOp::None, "/interfaces/interface[name=eth0]", None),
            e(
                EditOp::Delete,
                "/interfaces/interface[name=eth0]/description",
                None
            ),
        ]
    );
    // a non-presence container gives no `none` edit: it is not a stored node
    let xml = format!(
        r#"<interfaces xmlns="urn:ifs" xmlns:nc="{NC}"><interface nc:operation="remove"><name>eth9</name></interface></interfaces>"#
    );
    let tree = s.edit_tree_from_xml(&xml).unwrap();
    let got = s.edits_from_tree(&tree, EditOp::None).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].op, EditOp::Remove);
    // a presence container gives one
    let xml =
        format!(r#"<sys xmlns="urn:ifs" xmlns:nc="{NC}"><p><x nc:operation="delete"/></p></sys>"#);
    let tree = s.edit_tree_from_xml(&xml).unwrap();
    let got = s.edits_from_tree(&tree, EditOp::None).unwrap();
    assert_eq!((got[0].op, got[0].path.as_str()), (EditOp::None, "/sys/p"));
}

#[test]
fn default_none_creates_the_first_entry_below_a_container() {
    let d = dir("none-first");
    let mut db = Yangdb::new(move || {
        let mut s = SchemaSet::new();
        s.add_search_path(standard());
        s.load_file(d.join("ifs.yang")).unwrap();
        s
    });
    let s = schema("none-first-edits");
    let xml = format!(
        r#"<sys xmlns="urn:ifs" xmlns:nc="{NC}"><l nc:operation="create"><k>n</k></l></sys>"#
    );
    let list = s
        .edits_from_tree(&s.edit_tree_from_xml(&xml).unwrap(), EditOp::None)
        .unwrap();
    db.apply("a", Store::Running, &list).unwrap();
    assert_eq!(
        db.get(Store::Running, "/sys/l[k=n]/k").as_deref(),
        Some("n")
    );
}

#[test]
fn an_empty_presence_container_stays() {
    let s = schema("presence");
    let xml = format!(r#"<sys xmlns="urn:ifs" xmlns:nc="{NC}"><p/></sys>"#);
    let tree = s.edit_tree_from_xml(&xml).unwrap();
    let merge: Vec<_> = s.edits_from_tree(&tree, EditOp::Merge).unwrap();
    assert_eq!(merge.len(), 1);
    assert_eq!(
        Node::from_yaml(merge[0].yaml.as_deref().unwrap()).unwrap(),
        Node::from_yaml("sys: {p: {}}").unwrap()
    );
    // in the payload of a point too
    let xml = format!(r#"<sys xmlns="urn:ifs" xmlns:nc="{NC}" nc:operation="replace"><p/></sys>"#);
    let tree = s.edit_tree_from_xml(&xml).unwrap();
    let got = s.edits_from_tree(&tree, EditOp::Merge).unwrap();
    assert_eq!(
        Node::from_yaml(got[0].yaml.as_deref().unwrap()).unwrap(),
        Node::from_yaml("p: {}").unwrap()
    );
    // an empty non-presence container gives nothing
    let xml = r#"<sys xmlns="urn:ifs"/>"#.to_string();
    let tree = s.edit_tree_from_xml(&xml).unwrap();
    assert!(s.edits_from_tree(&tree, EditOp::Merge).unwrap().is_empty());
}

#[test]
fn an_entry_without_its_key_is_an_invalid_value() {
    let s = schema("no-key");
    for default in [EditOp::Merge, EditOp::None] {
        let body = r#"<interface><description nc:operation="delete"/></interface>"#;
        let tree = s.edit_tree_from_xml(&config(body)).unwrap();
        let e = s.edits_from_tree(&tree, default).unwrap_err();
        assert!(matches!(e, Error::InvalidValue(_)), "{e:?}");
    }
    let tree = s
        .edit_tree_from_xml(&config("<interface><mtu>1</mtu></interface>"))
        .unwrap();
    assert!(matches!(
        s.edits_from_tree(&tree, EditOp::Merge),
        Err(Error::InvalidValue(_))
    ));
}

#[test]
fn a_point_below_delete_or_remove_is_an_invalid_value() {
    let s = schema("below");
    for op in ["delete", "remove"] {
        let body = format!(
            r#"<interface nc:operation="{op}"><name>eth0</name><mtu nc:operation="merge">1</mtu></interface>"#
        );
        let tree = s.edit_tree_from_xml(&config(&body)).unwrap();
        let e = s.edits_from_tree(&tree, EditOp::Merge).unwrap_err();
        assert!(matches!(e, Error::InvalidValue(_)), "{op}: {e:?}");
    }
    // a point below merge, replace or create is allowed
    let body = r#"<interface nc:operation="create"><name>eth0</name><mtu nc:operation="merge">1</mtu></interface>"#;
    assert_eq!(edits(&s, body, EditOp::Merge).len(), 2);
}

#[test]
fn a_point_on_a_key_leaf_is_an_invalid_value() {
    let s = schema("key-point");
    let body = r#"<interface><name nc:operation="delete">eth0</name></interface>"#;
    let tree = s.edit_tree_from_xml(&config(body)).unwrap();
    let e = s.edits_from_tree(&tree, EditOp::Merge).unwrap_err();
    assert!(matches!(e, Error::InvalidValue(_)), "{e:?}");
}

#[test]
fn a_none_edit_of_a_missing_node_fails() {
    let d = dir("none-missing");
    let mut db = Yangdb::new(move || {
        let mut s = SchemaSet::new();
        s.add_search_path(standard());
        s.load_file(d.join("ifs.yang")).unwrap();
        s
    });
    let start = "interfaces:\n  interface:\n    - {name: eth0, enabled: true}\n";
    db.edit("a", Store::Running, "/", start).unwrap();
    let s = schema("none-missing-edits");
    let ok = config("<interface><name>eth0</name><enabled>false</enabled></interface>");
    let list = s
        .edits_from_tree(&s.edit_tree_from_xml(&ok).unwrap(), EditOp::None)
        .unwrap();
    db.apply("a", Store::Running, &list).unwrap();
    // `none` does not write the value
    let enabled = "/interfaces/interface[name=eth0]/enabled";
    assert_eq!(db.get(Store::Running, enabled).as_deref(), Some("true"));
    let missing = config("<interface><name>eth1</name><mtu>1</mtu></interface>");
    let list = s
        .edits_from_tree(&s.edit_tree_from_xml(&missing).unwrap(), EditOp::None)
        .unwrap();
    let e = db.apply("a", Store::Running, &list).unwrap_err();
    assert!(matches!(e, Error::DataMissing(_)), "{e:?}");
}
