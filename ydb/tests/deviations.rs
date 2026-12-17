//! `deviate add`, `replace` and `delete` (RFC 7950 §7.20.3.2). The deviations are in
//! module `dev`, which imports the module `base` that they change.

use ydb::{SchemaSet, WarningClass, WarningKind, Ydb};

const BASE: &str = r#"module base {
  yang-version 1.1;
  namespace "urn:base";
  prefix b;
  container sys {
    must "count(user) < 100";
    leaf port { type uint16; }
    leaf name { type string; default "box"; }
    leaf mode { type string; mandatory true; }
    leaf-list dns { type string; max-elements 8; default "a"; default "b"; }
    list user {
      key id;
      unique "mail";
      leaf id { type string; }
      leaf mail { type string; }
      leaf phone { type string; }
    }
    container stats { leaf up { type uint32; } }
    choice how { case one { leaf l1 { type string; } } case two { leaf l2 { type string; } } }
  }
}
"#;

/// The modules `base` and `dev` (with `body`) in a new directory.
fn files(test: &str, body: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ydb-dev-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("base.yang"), BASE).unwrap();
    let dev = format!(
        "module dev {{\n  yang-version 1.1;\n  namespace \"urn:dev\";\n  prefix d;\n  \
         import base {{ prefix b; }}\n  typedef small {{ type uint8 {{ range \"1..10\"; }} }}\n{body}\n}}\n"
    );
    std::fs::write(dir.join("dev.yang"), dev).unwrap();
    dir.join("dev.yang")
}

fn db(test: &str, body: &str) -> Ydb {
    let mut d = Ydb::new("t");
    d.load_yang(files(test, body))
        .unwrap_or_else(|e| panic!("{e}\n{body}"));
    d
}

/// The load of `dev` with `body`, lenient, and its warnings of kind `InvalidDeviate`.
fn invalid(test: &str, body: &str) -> Vec<String> {
    let f = files(test, body);
    assert!(
        SchemaSet::new().load_file(&f).is_err(),
        "a strict load fails: {body}"
    );
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    s.warnings()
        .iter()
        .filter(|w| w.kind == WarningKind::InvalidDeviate)
        .map(|w| w.message.clone())
        .collect()
}

fn ok(d: &mut Ydb, yaml: &str) {
    let r = d.write(yaml).map_err(|e| e.to_string());
    assert!(r.is_ok(), "{yaml}: {r:?}");
    let issues = d.validate();
    assert!(issues.is_empty(), "{yaml}: {issues:?}");
}

fn refused(d: &mut Ydb, yaml: &str) {
    let refused = d.write(yaml).is_err() || !d.validate().is_empty();
    assert!(refused, "{yaml}");
}

const SYS: &str = "sys:\n  mode: m\n";

#[test]
fn replace_type_uses_a_type_of_the_deviation_module() {
    let mut d = db(
        "type",
        "  deviation /b:sys/b:port { deviate replace { type d:small; } }",
    );
    ok(&mut d, "sys: {mode: m, port: 5}\n");
    let mut d = db(
        "type",
        "  deviation /b:sys/b:port { deviate replace { type d:small; } }",
    );
    refused(&mut d, "sys: {mode: m, port: 500}\n");
}

#[test]
fn add_default_gives_a_leaf_a_default() {
    let mut d = db(
        "add-default",
        "  deviation /b:sys/b:port { deviate add { default 22; } }",
    );
    ok(&mut d, SYS);
    assert_eq!(d.get("/sys/port").as_deref(), Some("22"));
}

#[test]
fn replace_and_delete_default() {
    let mut d = db(
        "rep-default",
        "  deviation /b:sys/b:name { deviate replace { default olt; } }",
    );
    ok(&mut d, SYS);
    assert_eq!(d.get("/sys/name").as_deref(), Some("olt"));
    let mut d = db(
        "del-default",
        "  deviation /b:sys/b:name { deviate delete { default box; } }",
    );
    ok(&mut d, SYS);
    assert_eq!(d.get("/sys/name"), None);
}

#[test]
fn replace_mandatory_makes_a_leaf_optional() {
    let mut d = db(
        "mandatory",
        "  deviation /b:sys/b:mode { deviate replace { mandatory false; } }",
    );
    ok(&mut d, "sys: {port: 1}\n");
    let mut d = db("mandatory-base", "");
    refused(&mut d, "sys: {port: 1}\n");
}

#[test]
fn replace_and_add_the_number_of_elements() {
    let body = "  deviation /b:sys/b:dns { deviate replace { max-elements 2; } }\n  \
                deviation /b:sys/b:user { deviate add { max-elements 1; } }";
    let mut d = db("elements", body);
    ok(&mut d, "sys: {mode: m, dns: [x, y], user: [{id: a}]}\n");
    let mut d = db("elements", body);
    refused(&mut d, "sys: {mode: m, dns: [x, y, z]}\n");
    let mut d = db("elements", body);
    refused(&mut d, "sys: {mode: m, user: [{id: a}, {id: b}]}\n");
}

#[test]
fn add_and_delete_must() {
    let body = "  deviation /b:sys { deviate add { must \"not(b:port = 23)\"; } }";
    let mut d = db("add-must", body);
    ok(&mut d, "sys: {mode: m, port: 22}\n");
    let mut d = db("add-must", body);
    refused(&mut d, "sys: {mode: m, port: 23}\n");
    let body = "  deviation /b:sys { deviate delete { must \"count(user) < 100\"; } }";
    let s = db("del-must", body);
    let sys = s
        .schema()
        .unwrap()
        .roots()
        .iter()
        .find(|n| n.name == "sys")
        .unwrap()
        .clone();
    assert!(sys.musts.is_empty(), "{:?}", sys.musts);
}

#[test]
fn add_and_delete_unique() {
    let two = "sys:\n  mode: m\n  user:\n    - {id: a, mail: x, phone: p}\n    - {id: b, mail: y, phone: p}\n";
    let mut d = db(
        "add-unique",
        "  deviation /b:sys/b:user { deviate add { unique phone; } }",
    );
    refused(&mut d, two);
    let same_mail = "sys:\n  mode: m\n  user:\n    - {id: a, mail: x}\n    - {id: b, mail: x}\n";
    let mut d = db(
        "del-unique",
        "  deviation /b:sys/b:user { deviate delete { unique mail; } }",
    );
    ok(&mut d, same_mail);
}

#[test]
fn replace_config_false_makes_a_subtree_state_data() {
    let s = db(
        "config",
        "  deviation /b:sys/b:stats { deviate replace { config false; } }",
    );
    let schema = s.schema().unwrap();
    let sys = schema.roots().iter().find(|n| n.name == "sys").unwrap();
    let stats = sys.children.iter().find(|n| n.name == "stats").unwrap();
    assert!(!stats.config);
    assert!(stats.children.iter().all(|c| !c.config));
}

#[test]
fn several_deviates_of_one_deviation_apply_in_order() {
    let body = "  deviation /b:sys/b:name { deviate delete { default box; } deviate add { default olt; } }";
    let mut d = db("order", body);
    ok(&mut d, SYS);
    assert_eq!(d.get("/sys/name").as_deref(), Some("olt"));
}

#[test]
fn add_of_a_property_that_the_target_has_is_invalid() {
    let w = invalid(
        "add-twice",
        "  deviation /b:sys/b:dns { deviate add { max-elements 3; } }",
    );
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("max-elements"), "{w:?}");
}

#[test]
fn replace_of_a_property_that_the_target_does_not_have_is_invalid() {
    let w = invalid(
        "rep-none",
        "  deviation /b:sys/b:port { deviate replace { default 1; } }",
    );
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("default"), "{w:?}");
}

#[test]
fn delete_with_another_argument_is_invalid() {
    let w = invalid(
        "del-other",
        "  deviation /b:sys/b:name { deviate delete { default other; } }",
    );
    assert_eq!(w.len(), 1, "{w:?}");
    let w = invalid(
        "del-must-other",
        "  deviation /b:sys { deviate delete { must \"true()\"; } }",
    );
    assert_eq!(w.len(), 1, "{w:?}");
}

#[test]
fn a_property_that_does_not_apply_to_the_target_is_invalid() {
    let w = invalid(
        "not-apply",
        "  deviation /b:sys/b:stats { deviate add { max-elements 3; } }",
    );
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(
        WarningKind::InvalidDeviate.class(),
        WarningClass::Conformance
    );
}

#[test]
fn a_deviate_of_a_target_that_does_not_exist_is_reported() {
    let f = files(
        "no-target",
        "  deviation /b:sys/b:nope { deviate add { default 1; } }",
    );
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    assert!(
        s.warnings()
            .iter()
            .any(|w| w.kind == WarningKind::DeviationTargetNotFound),
        "{:?}",
        s.warnings()
    );
}

#[test]
fn a_deviate_combination_the_grammar_forbids_is_invalid() {
    // RFC 7950 §14: `replace` has no `must` or `unique`, and `delete` has no
    // `mandatory`, `min-elements`, `max-elements`, `config` or `type`.
    for (test, body) in [
        (
            "rep-must",
            "  deviation /b:sys { deviate replace { must \"true()\"; } }",
        ),
        (
            "rep-unique",
            "  deviation /b:sys/b:user { deviate replace { unique phone; } }",
        ),
        (
            "del-mandatory",
            "  deviation /b:sys/b:mode { deviate delete { mandatory true; } }",
        ),
        (
            "del-max",
            "  deviation /b:sys/b:dns { deviate delete { max-elements 8; } }",
        ),
        (
            "del-config",
            "  deviation /b:sys/b:stats { deviate delete { config true; } }",
        ),
        (
            "add-type",
            "  deviation /b:sys/b:port { deviate add { type uint8; } }",
        ),
    ] {
        let w = invalid(test, body);
        assert_eq!(w.len(), 1, "{body}: {w:?}");
    }
}

#[test]
fn replace_config_true_restores_the_children() {
    // `sys` goes to state data and back. A child with no `config` of its own follows
    // it again, and a child with `config false` of its own stays state data.
    let body = "  deviation /b:sys { deviate replace { config false; } }\n  \
                deviation /b:sys/b:stats { deviate add { config false; } }\n  \
                deviation /b:sys { deviate replace { config true; } }";
    let s = db("config-true", body);
    let schema = s.schema().unwrap();
    let sys = schema.roots().iter().find(|n| n.name == "sys").unwrap();
    assert!(sys.config);
    let port = sys.children.iter().find(|n| n.name == "port").unwrap();
    assert!(
        port.config,
        "a child with no `config` of its own follows its parent again"
    );
    let stats = sys.children.iter().find(|n| n.name == "stats").unwrap();
    assert!(
        !stats.config,
        "a child with `config false` of its own stays state data"
    );
    assert!(stats.children.iter().all(|c| !c.config));
}

#[test]
fn config_true_below_state_data_stays_state_data() {
    // RFC 7950 7.21.1: no node below a node with `config false` has `config true`.
    let body = "  deviation /b:sys { deviate replace { config false; } }\n  \
                deviation /b:sys/b:stats { deviate add { config true; } }";
    let s = db("config-below-state", body);
    let schema = s.schema().unwrap();
    let sys = schema.roots().iter().find(|n| n.name == "sys").unwrap();
    assert!(!sys.config);
    let stats = sys.children.iter().find(|n| n.name == "stats").unwrap();
    assert!(!stats.config, "a child of state data is state data");
    assert!(stats.children.iter().all(|c| !c.config));
}
