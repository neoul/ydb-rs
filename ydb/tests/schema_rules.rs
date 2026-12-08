//! Functional tests of YANG schema rules, one rule at a time. Every rule has at
//! least one case that must be accepted and one that must be rejected (or
//! reported). Errors and warnings of module loading are in `schema_errors.rs`.

use std::path::PathBuf;

use ydb::Ydb;

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn write(test: &str, name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ydb-schema-rules-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("{name}.yang"));
    std::fs::write(&f, text).unwrap();
    f
}

/// A YANG 1.1 module `t` with `body` after the header.
fn module11(body: &str) -> String {
    format!("module t {{\n  yang-version 1.1;\n  namespace \"urn:t\";\n  prefix t;\n{body}\n}}\n")
}

/// A database with `module` loaded.
fn db_with(test: &str, module: &str) -> Ydb {
    let f = write(test, "t", module);
    let mut db = Ydb::new(test);
    db.load_yang(&f)
        .unwrap_or_else(|e| panic!("module should load: {e}\n{module}"));
    db
}

fn issues(db: &Ydb) -> Vec<String> {
    db.validate().iter().map(|i| i.to_string()).collect()
}

// ---------------------------------------------------------------------------
// `when` and `mandatory` / `min-elements` / mandatory choice (interim rule:
// a node with `when` is not required while it is absent; `when` is not evaluated)
// ---------------------------------------------------------------------------

#[test]
fn mandatory_leaf_without_when_is_required() {
    let mut db = db_with(
        "m-plain",
        &module11(
            "  container c { leaf k { type string; } leaf m { type string; mandatory true; } }",
        ),
    );
    db.write("c: {k: x}\n").unwrap();
    assert_eq!(issues(&db), [".c.m: mandatory leaf is missing"]);
}

#[test]
fn mandatory_leaf_with_when_is_not_required_while_absent() {
    let db = db_with(
        "m-when",
        &module11("  container c { leaf k { type string; }\n    leaf m { when \"../k = 'x'\"; type string; mandatory true; } }"),
    );
    assert_eq!(issues(&db), Vec::<String>::new());
}

#[test]
fn mandatory_leaf_with_when_is_still_valid_when_present() {
    let mut db = db_with(
        "m-when-present",
        &module11("  container c { leaf k { type string; }\n    leaf m { when \"../k = 'x'\"; type string; mandatory true; } }"),
    );
    db.write("c: {k: x, m: given}\n").unwrap();
    assert_eq!(issues(&db), Vec::<String>::new());
}

#[test]
fn mandatory_inside_a_present_when_container_is_still_checked() {
    let body = "  container c { container x { when \"true()\"; leaf m { type string; mandatory true; } } }";
    let mut db = db_with("m-when-container", &module11(body));
    assert_eq!(issues(&db), Vec::<String>::new(), "x absent: not required");
    db.write("c: {x: {}}\n").unwrap();
    assert_eq!(
        issues(&db),
        [".c.x.m: mandatory leaf is missing"],
        "x present: m is required"
    );
}

#[test]
fn augment_with_when_does_not_require_its_mandatory_leaf() {
    let body = "  container c { leaf kind { type string; } }
  augment \"/c\" { when \"../kind = 'x'\"; leaf extra { type string; mandatory true; } }";
    let mut db = db_with("aug-when", &module11(body));
    db.write("c: {kind: y}\n").unwrap();
    assert_eq!(issues(&db), Vec::<String>::new());
}

#[test]
fn augment_without_when_requires_its_mandatory_leaf() {
    let body = "  container c { leaf kind { type string; } }
  augment \"/c\" { leaf extra { type string; mandatory true; } }";
    let mut db = db_with("aug-plain", &module11(body));
    db.write("c: {kind: y}\n").unwrap();
    assert_eq!(issues(&db), [".c.extra: mandatory leaf is missing"]);
}

#[test]
fn uses_with_when_does_not_require_grouped_mandatory_leaf() {
    let body = "  grouping g { leaf m { type string; mandatory true; } }
  container c { leaf kind { type string; } uses g { when \"../kind = 'x'\"; } }";
    let mut db = db_with("uses-when", &module11(body));
    db.write("c: {kind: y}\n").unwrap();
    assert_eq!(issues(&db), Vec::<String>::new());
}

#[test]
fn uses_without_when_requires_grouped_mandatory_leaf() {
    let body = "  grouping g { leaf m { type string; mandatory true; } }
  container c { leaf kind { type string; } uses g; }";
    let mut db = db_with("uses-plain", &module11(body));
    db.write("c: {kind: y}\n").unwrap();
    assert_eq!(issues(&db), [".c.m: mandatory leaf is missing"]);
}

#[test]
fn min_elements_with_when_is_not_required_while_absent() {
    let body = "  container c { leaf kind { type string; }
    leaf-list v { when \"../kind = 'x'\"; type string; min-elements 1; } }";
    let mut db = db_with("min-when", &module11(body));
    db.write("c: {kind: y}\n").unwrap();
    assert_eq!(issues(&db), Vec::<String>::new());
}

#[test]
fn min_elements_without_when_is_required() {
    let body = "  container c { leaf kind { type string; }
    leaf-list v { type string; min-elements 1; } }";
    let mut db = db_with("min-plain", &module11(body));
    db.write("c: {kind: y}\n").unwrap();
    assert_eq!(issues(&db), [".c.v: 0 entries; min-elements is 1"]);
}

#[test]
fn mandatory_choice_with_when_is_not_required_while_absent() {
    let body = "  container c { leaf kind { type string; }
    choice ch { when \"../kind = 'x'\"; mandatory true; leaf a { type string; } leaf b { type string; } } }";
    let mut db = db_with("choice-when", &module11(body));
    db.write("c: {kind: y}\n").unwrap();
    assert_eq!(issues(&db), Vec::<String>::new());
}

#[test]
fn mandatory_choice_without_when_is_required() {
    let body = "  container c { leaf kind { type string; }
    choice ch { mandatory true; leaf a { type string; } leaf b { type string; } } }";
    let mut db = db_with("choice-plain", &module11(body));
    db.write("c: {kind: y}\n").unwrap();
    assert_eq!(issues(&db), [".c: mandatory choice `ch` has no case"]);
}
