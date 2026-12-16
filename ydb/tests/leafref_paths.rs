//! The `path` of a leafref (RFC 7950 §9.9.2, §6.4.1): predicates, prefixes and the
//! namespace of unprefixed names. Each rule has a case that passes and one that is
//! reported.

use std::path::PathBuf;

use ydb::{SchemaSet, Ydb};

fn dir(test: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ydb-leafref-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A database with the modules `(name, text)` loaded in this order.
fn db(test: &str, modules: &[(&str, &str)]) -> Ydb {
    let d = dir(test);
    let mut s = SchemaSet::new();
    for (name, text) in modules {
        let f = d.join(format!("{name}.yang"));
        std::fs::write(&f, text).unwrap();
        s.load_file(&f)
            .unwrap_or_else(|e| panic!("{name} should load: {e}"));
    }
    let mut db = Ydb::new(test);
    db.set_schema(s);
    db
}

fn issues(db: &Ydb) -> Vec<String> {
    db.validate().iter().map(|i| i.to_string()).collect()
}

// --- predicates (§9.9.2, the example of §9.9.6) -------------------------------------

const ADDRESS: &str = r#"module m { yang-version 1.1; namespace "urn:m"; prefix m;
  list interface { key name; leaf name { type string; }
    list address { key ip; leaf ip { type string; } } }
  container default-address {
    leaf ifname { type leafref { path "../../interface/name"; } }
    leaf address { type leafref {
      path "../../interface[name = current()/../ifname]/address/ip"; } } } }"#;

const INTERFACES: &str = "interface:
  - {name: eth0, address: [{ip: 192.0.2.1}, {ip: 192.0.2.2}]}
  - {name: lo, address: [{ip: 127.0.0.1}]}
";

#[test]
fn a_leafref_with_a_predicate_finds_its_value_in_the_entry_the_predicate_selects() {
    let mut d = db("pred-ok", &[("m", ADDRESS)]);
    d.write(&format!(
        "{INTERFACES}default-address: {{ifname: eth0, address: 192.0.2.2}}\n"
    ))
    .unwrap();
    assert_eq!(issues(&d), Vec::<String>::new());
}

#[test]
fn a_leafref_with_a_predicate_refuses_a_value_of_another_entry() {
    let mut d = db("pred-bad", &[("m", ADDRESS)]);
    // 127.0.0.1 is an address of `lo`, not of `eth0`
    d.write(&format!(
        "{INTERFACES}default-address: {{ifname: eth0, address: 127.0.0.1}}\n"
    ))
    .unwrap();
    let i = issues(&d);
    assert_eq!(i.len(), 1, "{i:?}");
    assert!(
        i[0].contains(".default-address.address") && i[0].contains("has no target"),
        "{i:?}"
    );
}

// --- prefixes: two modules with the same local name ---------------------------------

const BASE: &str = r#"module base { yang-version 1.1; namespace "urn:base"; prefix b;
  container c { } }"#;
const AUG_A: &str = r#"module aug-a { yang-version 1.1; namespace "urn:a"; prefix a;
  import base { prefix b; }
  augment "/b:c" { leaf x { type string { pattern "[0-9a-z]+"; } } } }"#;
const AUG_B: &str = r#"module aug-b { yang-version 1.1; namespace "urn:aug-b"; prefix ab;
  import base { prefix b; }
  augment "/b:c" { leaf x { type string { pattern "[a-z]+"; } } }
  leaf ref { type leafref { path "/b:c/ab:x"; } } }"#;

fn two_x(test: &str) -> Ydb {
    db(test, &[("base", BASE), ("aug-a", AUG_A), ("aug-b", AUG_B)])
}

#[test]
fn a_prefixed_leafref_has_the_type_of_the_node_of_that_module() {
    let mut d = two_x("same-name-type-ok");
    // `x` of aug-b takes letters only
    d.write("c: {aug-a:x: \"7\", aug-b:x: abc}\nref: abc\n")
        .unwrap();
    assert_eq!(issues(&d), Vec::<String>::new());
}

#[test]
fn a_prefixed_leafref_refuses_a_value_that_only_the_other_module_accepts() {
    let mut d = two_x("same-name-type-bad");
    // 7 is a value for `x` of aug-a only
    assert!(d
        .write("c: {aug-a:x: \"7\", aug-b:x: abc}\nref: \"7\"\n")
        .is_err());
}

#[test]
fn a_prefixed_leafref_finds_its_instance_only_in_that_module() {
    let mut d = two_x("same-name-instance");
    // `x` of aug-a holds abc, but the leafref names `x` of aug-b, which holds xyz
    d.write("c: {aug-a:x: abc, aug-b:x: xyz}\nref: abc\n")
        .unwrap();
    let i = issues(&d);
    assert!(i.iter().any(|m| m.contains("has no target")), "{i:?}");
}

// --- prefixes in a typedef (§6.4.1: the module where the expression is written) ------

const LIB: &str = r#"module lib { yang-version 1.1; namespace "urn:lib"; prefix lib;
  container items { list item { key name; leaf name { type string; } } }
  typedef item-ref { type leafref { path "/lib:items/lib:item/lib:name"; } } }"#;
// The prefix `lib` of this module names this module, not the module `lib`.
const USER: &str = r#"module user { yang-version 1.1; namespace "urn:user"; prefix lib;
  import lib { prefix l; }
  container items { list item { key name; leaf name { type uint8; } } }
  leaf pick { type l:item-ref; } }"#;

fn typedef_db(test: &str) -> Ydb {
    db(test, &[("lib", LIB), ("user", USER)])
}

#[test]
fn a_prefix_in_a_typedef_path_names_a_module_imported_where_the_typedef_is() {
    let mut d = typedef_db("typedef-ok");
    d.write("lib:items: {item: [{name: red}]}\nuser:items: {item: [{name: 5}]}\npick: red\n")
        .unwrap();
    assert_eq!(issues(&d), Vec::<String>::new());
}

#[test]
fn a_prefix_in_a_typedef_path_does_not_find_a_node_of_the_module_that_uses_it() {
    let mut d = typedef_db("typedef-bad");
    // 5 is an item of `user`, not of `lib`
    d.write("lib:items: {item: [{name: red}]}\nuser:items: {item: [{name: 5}]}\npick: \"5\"\n")
        .unwrap();
    let i = issues(&d);
    assert!(i.iter().any(|m| m.contains("has no target")), "{i:?}");
}

#[test]
fn the_subset_of_a_prefixed_leafref_has_the_type_of_the_node_of_that_module() {
    let d = two_x("same-name-subset");
    let subset = d.schema().unwrap().subset("/ref").unwrap();
    let peer = SchemaSet::from_subset(&subset).unwrap();
    let mut node = ydb::Node::from_yaml("abc").unwrap();
    let at = ydb::path::Path::parse("/ref").unwrap();
    assert!(peer.annotate(&mut node, &at, true).is_ok());
    // 7 is a value for `x` of aug-a only
    let mut node = ydb::Node::from_yaml("\"7\"").unwrap();
    assert!(peer.annotate(&mut node, &at, true).is_err());
}

// --- unprefixed names in a typedef (§6.4.1: the module of the leaf that uses it) -----

const LIB_REL: &str = r#"module lib-rel { yang-version 1.1; namespace "urn:lr"; prefix lr;
  typedef name-ref { type leafref { path "../name"; } } }"#;
const OWNER: &str = r#"module owner { yang-version 1.1; namespace "urn:owner"; prefix o;
  import lib-rel { prefix lr; }
  container c { leaf name { type string { pattern "[a-z]+"; } }
    leaf pick { type lr:name-ref; } } }"#;
const OTHER: &str = r#"module other { yang-version 1.1; namespace "urn:other"; prefix x;
  import owner { prefix o; }
  augment "/o:c" { leaf name { type string { pattern "[0-9]+"; } } } }"#;

fn unprefixed(test: &str) -> Ydb {
    // `other` is loaded first, so its `name` comes first among the children of `c`
    db(
        test,
        &[("lib-rel", LIB_REL), ("owner", OWNER), ("other", OTHER)],
    )
}

#[test]
fn an_unprefixed_name_in_a_typedef_path_is_in_the_module_of_the_leaf() {
    let mut d = unprefixed("unprefixed-ok");
    d.write("c: {owner:name: abc, other:name: \"12\", pick: abc}\n")
        .unwrap();
    assert_eq!(issues(&d), Vec::<String>::new());
}

#[test]
fn an_unprefixed_name_in_a_typedef_path_does_not_find_a_node_of_another_module() {
    let mut d = unprefixed("unprefixed-bad");
    // 12 is a value of `name` of `other` only
    assert!(d
        .write("c: {owner:name: abc, other:name: \"12\", pick: \"12\"}\n")
        .is_err());
}

// --- a path that does not parse, and one that cannot be evaluated -------------------

fn warnings(test: &str, path: &str) -> Vec<String> {
    let f = dir(test).join("m.yang");
    let m = format!(
        r#"module m {{ yang-version 1.1; namespace "urn:m"; prefix m;
  leaf a {{ type string; }} leaf r {{ type leafref {{ path "{path}"; }} }} }}"#
    );
    std::fs::write(&f, m).unwrap();
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    s.warnings().iter().map(|w| w.to_string()).collect()
}

#[test]
fn a_path_that_parses_gives_no_warning() {
    assert_eq!(warnings("parse-ok", "../a"), Vec::<String>::new());
}

#[test]
fn a_path_that_does_not_parse_is_reported() {
    let w = warnings("parse-bad", "../a[");
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("path \"../a[\""), "{w:?}");
}

#[test]
fn a_path_that_cannot_be_evaluated_is_reported_by_validate() {
    let f = dir("eval-bad").join("m.yang");
    std::fs::write(
        &f,
        r#"module m { yang-version 1.1; namespace "urn:m"; prefix m;
  leaf a { type string; } leaf r { type leafref { path "../nope:a"; } } }"#,
    )
    .unwrap();
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    let mut d = Ydb::new("eval-bad");
    d.set_schema(s);
    d.write("a: x\nr: x\n").unwrap();
    let i = issues(&d);
    assert!(i.iter().any(|m| m.contains("cannot be evaluated")), "{i:?}");
}

// --- deref() follows the path as the leafref does (RFC 7950 §10.3.1) ----------------

const DEREF_USER: &str = r#"module user { yang-version 1.1; namespace "urn:user"; prefix lib;
  import lib { prefix l; }
  container items { list item { key name; leaf name { type uint8; } } }
  leaf pick { type l:item-ref; must "count(deref(.)) = 1" { error-message "no item"; } } }"#;

#[test]
fn deref_of_a_typedef_leafref_finds_the_node_of_the_module_of_the_typedef() {
    let mut d = db("deref-ok", &[("lib", LIB), ("user", DEREF_USER)]);
    d.write("lib:items: {item: [{name: red}]}\nuser:items: {item: [{name: 5}]}\npick: red\n")
        .unwrap();
    assert_eq!(issues(&d), Vec::<String>::new());
}

#[test]
fn deref_of_a_typedef_leafref_does_not_find_a_node_of_the_module_that_uses_it() {
    let mut d = db("deref-bad", &[("lib", LIB), ("user", DEREF_USER)]);
    d.write("lib:items: {item: [{name: red}]}\nuser:items: {item: [{name: 5}]}\npick: \"5\"\n")
        .unwrap();
    let i = issues(&d);
    assert!(i.iter().any(|m| m.contains("no item")), "{i:?}");
}
