//! RFC 7951 JSON encoding of YANG data. Each rule has an encoding that holds and
//! one that is rejected or differs.

use std::sync::Arc;

use serde_json::{json, Value};
use ydb::{Error, SchemaSet, Ydb};

const OTHER: &str = "module other { yang-version 1.1; namespace \"urn:o\"; prefix o;
  identity color; identity red { base color; }
  import top { prefix t; }
  augment '/t:top' { leaf bar { type boolean; } } }";

const TOP: &str = "module top { yang-version 1.1; namespace \"urn:t\"; prefix t;
  import other { prefix o; }
  identity base; identity eth { base base; }
  container top {
    leaf u8 { type uint8; }
    leaf i32 { type int32; }
    leaf u64 { type uint64; }
    leaf i64 { type int64; }
    leaf dec { type decimal64 { fraction-digits 2; } }
    leaf flag { type boolean; }
    leaf name { type string; }
    leaf nothing { type empty; }
    leaf mode { type enumeration { enum a; enum b; } }
    leaf bits { type bits { bit X; bit Y; } }
    leaf id { type identityref { base base; } }
    leaf col { type identityref { base o:color; } }
    leaf num-or-str { type union { type uint8; type string; } }
    leaf ref { type leafref { path '/top/u64'; } }
    leaf-list tags { type string; }
    leaf-list nums { type uint16; }
    list item { key name; leaf name { type string; } leaf size { type uint8; } }
    container inner { leaf x { type uint8; } }
  }
  leaf rootleaf { type string; }
}";

fn schema(test: &str) -> SchemaSet {
    let dir = std::env::temp_dir().join(format!("ydb-json-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("top.yang"), TOP).unwrap();
    let f = dir.join("other.yang");
    std::fs::write(&f, OTHER).unwrap();
    let mut s = SchemaSet::new();
    s.add_search_path(&dir);
    s.load_file(dir.join("top.yang")).unwrap();
    s.load_file(&f).unwrap();
    s
}

fn db(test: &str, yaml: &str) -> Ydb {
    let mut d = Ydb::new(test);
    d.set_schema(schema(test));
    d.write(yaml).unwrap();
    d
}

fn top(d: &Ydb) -> Value {
    d.encode_json("/")
        .unwrap()
        .get("top:top")
        .cloned()
        .expect("top:top")
}

// --- names (§4) -----------------------------------------------------------------

#[test]
fn top_level_members_are_qualified_and_children_of_the_same_module_are_not() {
    let d = db("names", "top: {u8: 5}\nrootleaf: r\n");
    let j = d.encode_json("/").unwrap();
    assert_eq!(j, json!({"top:top": {"u8": 5}, "top:rootleaf": "r"}));
}

#[test]
fn a_node_from_another_module_is_qualified_below_its_parent() {
    let d = db("aug", "top: {u8: 1}\n");
    let mut d = d;
    d.set("/top/other:bar", "true").unwrap();
    assert_eq!(top(&d)["other:bar"], json!(true));
    assert!(top(&d).get("bar").is_none());
}

#[test]
fn a_node_below_the_root_is_one_member_with_its_qualified_name() {
    let d = db("below", "top: {u8: 5, inner: {x: 7}}\n");
    assert_eq!(
        d.encode_json("/top").unwrap(),
        json!({"top:top": {"u8": 5, "inner": {"x": 7}}})
    );
    assert_eq!(
        d.encode_json("/top/inner").unwrap(),
        json!({"inner": {"x": 7}})
    );
    assert!(d.encode_json("/top/nope").is_err());
}

// --- values (§6) ----------------------------------------------------------------

#[test]
fn numbers_are_json_numbers_and_64_bit_and_decimal_are_strings() {
    let d = db(
        "nums",
        "top: {u8: 5, i32: -7, u64: 18446744073709551615, i64: -9, dec: 3.14}\n",
    );
    let t = top(&d);
    assert_eq!(t["u8"], json!(5));
    assert_eq!(t["i32"], json!(-7));
    assert_eq!(t["u64"], json!("18446744073709551615"));
    assert_eq!(t["i64"], json!("-9"));
    assert_eq!(t["dec"], json!("3.14"));
}

#[test]
fn boolean_empty_enum_bits_and_string_have_their_forms() {
    let d = db(
        "forms",
        "top: {flag: true, nothing: , mode: b, bits: X Y, name: hi}\n",
    );
    let t = top(&d);
    assert_eq!(t["flag"], json!(true));
    assert_eq!(t["nothing"], json!([null]));
    assert_eq!(t["mode"], json!("b"));
    assert_eq!(t["bits"], json!("X Y"));
    assert_eq!(t["name"], json!("hi"));
}

#[test]
fn an_identityref_is_qualified_only_for_another_module() {
    let d = db("ident", "top: {id: eth, col: other:red}\n");
    let t = top(&d);
    assert_eq!(t["id"], json!("eth"), "same module as the leaf");
    assert_eq!(t["col"], json!("other:red"), "identity from another module");
}

#[test]
fn a_union_value_has_the_json_type_of_the_member_it_matches() {
    let d = db("union", "top: {num-or-str: 7}\n");
    assert_eq!(top(&d)["num-or-str"], json!(7));
    let d = db("union2", "top: {num-or-str: hello}\n");
    assert_eq!(top(&d)["num-or-str"], json!("hello"));
}

#[test]
fn a_leafref_has_the_type_of_its_target() {
    let d = db("leafref", "top: {u64: 5, ref: 5}\n");
    assert_eq!(top(&d)["ref"], json!("5"), "uint64 target: a string");
}

// --- lists and leaf-lists (§5.3, §5.4) ---------------------------------------------

#[test]
fn a_list_is_an_array_of_objects_and_a_leaf_list_an_array_of_values() {
    let d = db(
        "lists",
        "top:\n  item:\n    - {name: b, size: 2}\n    - {name: a, size: 1}\n  tags: [x, y]\n  nums: [3, 4]\n",
    );
    let t = top(&d);
    let items = t["item"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.contains(&json!({"name": "a", "size": 1})));
    assert!(items.contains(&json!({"name": "b", "size": 2})));
    assert_eq!(t["tags"], json!(["x", "y"]));
    assert_eq!(t["nums"], json!([3, 4]), "numbers, not strings");
}

#[test]
fn a_list_entry_is_wrapped_in_its_list_array() {
    let d = db("entry", "top:\n  item:\n    - {name: a, size: 1}\n");
    assert_eq!(
        d.encode_json("/top/item[name=a]").unwrap(),
        json!({"item": [{"name": "a", "size": 1}]})
    );
}

// --- decoding ---------------------------------------------------------------------

#[test]
fn decoding_what_was_encoded_gives_the_same_data() {
    let src = db(
        "roundtrip",
        "top:\n  u8: 5\n  u64: 18446744073709551615\n  flag: true\n  nothing: \n  mode: a\n  id: eth\n  col: other:red\n  tags: [x, y]\n  nums: [1, 2]\n  item:\n    - {name: a, size: 1}\nrootleaf: r\n",
    );
    let j = src.encode_json("/").unwrap();
    let mut dst = Ydb::new("roundtrip2");
    dst.set_schema(schema("roundtrip2"));
    dst.decode_json("/", &j).unwrap();
    assert_eq!(dst.encode_json("/").unwrap(), j);
    assert_eq!(dst.get("/top/u8").as_deref(), Some("5"));
    assert!(dst.validate().is_empty());
}

#[test]
fn a_json_type_that_does_not_fit_the_yang_type_is_rejected() {
    let mut d = Ydb::new("wrongtype");
    d.set_schema(schema("wrongtype"));
    for (bad, why) in [
        (json!({"top:top": {"u8": "5"}}), "string for uint8"),
        (json!({"top:top": {"u64": 5}}), "number for uint64"),
        (json!({"top:top": {"flag": "true"}}), "string for boolean"),
        (json!({"top:top": {"nothing": null}}), "null for empty"),
        (json!({"top:top": {"name": 5}}), "number for string"),
        (json!({"top:top": {"tags": "x"}}), "scalar for leaf-list"),
        (
            json!({"top:top": {"item": {"name": "a"}}}),
            "object for list",
        ),
        (json!({"top:top": []}), "array for container"),
    ] {
        let e = d.decode_json("/", &bad).unwrap_err();
        assert!(
            matches!(e, Error::Validation(_) | Error::Constraint(_)),
            "{why}: {e}"
        );
    }
    assert!(d.node("/top").is_none(), "nothing was written");
}

#[test]
fn a_top_level_member_must_be_qualified_and_names_must_exist() {
    let mut d = Ydb::new("qualify");
    d.set_schema(schema("qualify"));
    let e = d.decode_json("/", &json!({"top": {}})).unwrap_err();
    assert!(e.to_string().contains("qualified"), "{e}");
    assert!(d.decode_json("/", &json!({"top:nope": 1})).is_err());
    assert!(
        d.decode_json("/", &json!({"other:top": {}})).is_err(),
        "wrong module"
    );
    assert!(
        d.decode_json("/", &json!({"top:top": {"@x": 1}})).is_err(),
        "metadata"
    );
    assert!(d.decode_json("/", &json!([1])).is_err(), "not an object");
}

#[test]
fn a_node_can_be_decoded_at_its_path() {
    let mut d = Ydb::new("atpath");
    d.set_schema(schema("atpath"));
    d.decode_json("/top/inner", &json!({"inner": {"x": 9}}))
        .unwrap();
    assert_eq!(d.get("/top/inner/x").as_deref(), Some("9"));
    assert!(d
        .decode_json("/top/inner", &json!({"inner": {"x": "9"}}))
        .is_err());
    assert!(d.decode_json("/top/inner", &json!({"other": 1})).is_err());
}

#[test]
fn a_value_the_type_rejects_is_rejected_after_decoding() {
    let mut d = Ydb::new("range");
    d.set_schema(schema("range"));
    assert!(
        d.decode_json("/", &json!({"top:top": {"u8": 300}}))
            .is_err(),
        "out of range"
    );
    assert!(
        d.decode_json("/", &json!({"top:top": {"mode": "zzz"}}))
            .is_err(),
        "not an enum"
    );
}

// --- without a schema, and through a mount -------------------------------------------

#[test]
fn encoding_without_a_schema_fails() {
    let d = Ydb::new("noschema");
    assert!(d.encode_json("/").is_err());
}

#[test]
fn a_mounted_schema_is_used_for_its_subtree() {
    let mut d = Ydb::new("mount");
    let mut root = SchemaSet::new();
    let dir = std::env::temp_dir().join(format!("ydb-json-{}-mountroot", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("dev.yang"),
        "module dev { yang-version 1.1; namespace \"urn:d\"; prefix d; container devices { list device { key name; leaf name { type string; } } } }",
    )
    .unwrap();
    root.load_file(dir.join("dev.yang")).unwrap();
    d.set_schema(root);
    d.attach(
        "/devices/device[name=*]/config",
        Arc::new(schema("mountchild")),
    )
    .unwrap();
    d.write("devices:\n  device:\n    - name: r1\n      config:\n        top: {u8: 5, u64: 7}\n")
        .unwrap();
    let j = d.encode_json("/").unwrap();
    let cfg = &j["dev:devices"]["device"][0]["config"];
    assert_eq!(cfg["top:top"], json!({"u8": 5, "u64": "7"}), "{j}");
    // and back
    let mut e = Ydb::new("mount2");
    let mut root2 = SchemaSet::new();
    root2.load_file(dir.join("dev.yang")).unwrap();
    e.set_schema(root2);
    e.attach(
        "/devices/device[name=*]/config",
        Arc::new(schema("mountchild2")),
    )
    .unwrap();
    e.decode_json("/", &j).unwrap();
    assert_eq!(
        e.get("/devices/device[name=r1]/config/top/u64").as_deref(),
        Some("7")
    );
    assert!(e.decode_json("/", &json!({"dev:devices": {"device": [{"name": "r2", "config": {"top:top": {"u8": "x"}}}]}})).is_err());
}
