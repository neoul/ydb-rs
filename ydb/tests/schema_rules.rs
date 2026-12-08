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

// ---------------------------------------------------------------------------
// `yang-version` (RFC 7950 §7.1.2): absent or `1` is YANG 1.0, `1.1` is YANG 1.1,
// anything else is a conformance problem
// ---------------------------------------------------------------------------

use ydb::{Error, SchemaSet, WarningClass, WarningKind, YangVersion};

fn version_module(version_stmt: &str) -> String {
    format!("module t {{\n  {version_stmt}\n  namespace \"urn:t\";\n  prefix t;\n  leaf x {{ type string; }}\n}}\n")
}

fn loaded_version(test: &str, version_stmt: &str) -> YangVersion {
    let db = db_with(test, &version_module(version_stmt));
    db.schema().unwrap().modules()[0].version
}

#[test]
fn yang_version_1_is_yang_1_0() {
    assert_eq!(loaded_version("v-1", "yang-version 1;"), YangVersion::V1);
}

#[test]
fn yang_version_1_1_is_yang_1_1() {
    assert_eq!(
        loaded_version("v-11", "yang-version 1.1;"),
        YangVersion::V11
    );
}

#[test]
fn missing_yang_version_is_yang_1_0() {
    assert_eq!(loaded_version("v-none", ""), YangVersion::V1);
}

#[test]
fn quoted_yang_version_is_read_like_unquoted() {
    assert_eq!(
        loaded_version("v-quoted", "yang-version \"1.1\";"),
        YangVersion::V11
    );
}

#[test]
fn yang_version_parse_accepts_only_1_and_1_1() {
    assert_eq!(YangVersion::parse("1"), Some(YangVersion::V1));
    assert_eq!(YangVersion::parse("1.1"), Some(YangVersion::V11));
    for bad in ["", "2", "1.2", "1.0", "9.9", "1.1.1", "v1"] {
        assert_eq!(YangVersion::parse(bad), None, "{bad:?}");
    }
}

#[test]
fn unknown_yang_version_fails_the_load_by_default() {
    let f = write("v-bad", "t", &version_module("yang-version 9.9;"));
    let mut db = Ydb::new("v-bad");
    match db.load_yang(&f) {
        Err(Error::Schema { line, msg, .. }) => {
            assert_eq!(line, 2);
            assert!(msg.contains("yang-version `9.9`"), "{msg}");
        }
        other => panic!("expected Error::Schema, got {other:?}"),
    }
    assert!(
        db.schema().map_or(true, |s| s.modules().is_empty()),
        "failed load leaves no module"
    );
}

#[test]
fn yang_version_1_0_is_not_accepted_as_a_value() {
    // RFC 7950 §7.1.2: the value for YANG 1.0 is `1`, not `1.0`.
    let f = write("v-10", "t", &version_module("yang-version 1.0;"));
    assert!(matches!(
        Ydb::new("v-10").load_yang(&f),
        Err(Error::Schema { .. })
    ));
}

#[test]
fn unknown_yang_version_is_a_warning_when_lenient_and_reads_as_1_0() {
    let f = write("v-lenient", "t", &version_module("yang-version 9.9;"));
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    let w = &s.warnings()[0];
    assert_eq!(w.kind, WarningKind::InvalidYangVersion);
    assert_eq!(w.kind.class(), WarningClass::Conformance);
    assert_eq!(s.modules()[0].version, YangVersion::V1);
}

#[test]
fn valid_yang_versions_give_no_warning() {
    for (i, v) in ["yang-version 1;", "yang-version 1.1;", ""]
        .iter()
        .enumerate()
    {
        let db = db_with(&format!("v-clean{i}"), &version_module(v));
        assert!(db.schema().unwrap().warnings().is_empty(), "{v:?}");
    }
}
