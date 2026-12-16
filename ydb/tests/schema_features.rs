//! `if-feature` (RFC 7950 §7.20.2, §7.18.1): which features are on, the
//! expression language, and what a false condition removes from the schema.
//! Every rule has a case where the condition holds and one where it does not.

use std::path::PathBuf;

use ydb::{Error, SchemaSet, WarningClass, WarningKind, Ydb};

fn write(test: &str, name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ydb-features-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("{name}.yang"));
    std::fs::write(&f, text).unwrap();
    f
}

/// Module `t` (YANG 1.1) with features f, g, h and `body`.
fn module(body: &str) -> String {
    format!(
        "module t {{\n  yang-version 1.1;\n  namespace \"urn:t\";\n  prefix t;\n  \
         feature f; feature g; feature h;\n{body}\n}}\n"
    )
}

fn load(test: &str, body: &str) -> SchemaSet {
    let f = write(test, "t", &module(body));
    let mut s = SchemaSet::new();
    s.load_file(&f)
        .unwrap_or_else(|e| panic!("should load: {e}\n{body}"));
    s
}

fn roots(s: &SchemaSet) -> Vec<String> {
    s.roots().iter().map(|n| n.name.clone()).collect()
}

fn present(s: &SchemaSet, name: &str) -> bool {
    roots(s).iter().any(|n| n == name)
}

// ---------------------------------------------------------------------------
// defaults and set_features
// ---------------------------------------------------------------------------

#[test]
fn every_feature_is_on_by_default() {
    let s = load("default", "  leaf x { if-feature f; type string; }");
    assert!(present(&s, "x"));
    assert!(s.features().iter().all(|f| f.enabled), "{:?}", s.features());
    assert_eq!(s.features().len(), 3);
}

#[test]
fn a_node_is_left_out_when_its_feature_is_off() {
    let mut s = load("off", "  leaf x { if-feature f; type string; }");
    s.set_features("t", &["g"]).unwrap();
    assert!(!present(&s, "x"));
}

#[test]
fn a_node_comes_back_when_its_feature_is_switched_on() {
    let mut s = load("back", "  leaf x { if-feature f; type string; }");
    s.set_features("t", &[]).unwrap();
    assert!(!present(&s, "x"));
    s.set_features("t", &["f"]).unwrap();
    assert!(present(&s, "x"));
}

#[test]
fn enable_all_features_restores_the_default() {
    let mut s = load("all", "  leaf x { if-feature f; type string; }");
    s.set_features("t", &[]).unwrap();
    s.enable_all_features("t").unwrap();
    assert!(present(&s, "x"));
    assert!(s.features().iter().all(|f| f.enabled));
}

#[test]
fn features_reports_which_are_on() {
    let mut s = load("report", "  leaf x { type string; }");
    s.set_features("t", &["g"]).unwrap();
    let on: Vec<_> = s
        .features()
        .iter()
        .filter(|f| f.enabled)
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(on, ["g"]);
}

#[test]
fn set_features_rejects_a_module_that_is_not_loaded() {
    let mut s = load("no-mod", "  leaf x { type string; }");
    assert!(matches!(
        s.set_features("nope", &["f"]),
        Err(Error::ModuleNotFound { .. })
    ));
}

#[test]
fn set_features_rejects_an_unknown_feature_and_changes_nothing() {
    let mut s = load("no-feat", "  leaf x { if-feature f; type string; }");
    s.set_features("t", &["f"]).unwrap();
    let r = s.set_features("t", &["zzz"]);
    assert!(
        matches!(r, Err(Error::Schema { ref msg, .. }) if msg.contains("zzz")),
        "{r:?}"
    );
    assert!(present(&s, "x"), "the previous choice is kept");
}

// ---------------------------------------------------------------------------
// expressions
// ---------------------------------------------------------------------------

/// Whether a leaf guarded by `expr` is in the schema when only `on` are switched on.
fn holds(test: &str, expr: &str, on: &[&str]) -> bool {
    let mut s = load(
        test,
        &format!("  leaf x {{ if-feature \"{expr}\"; type string; }}"),
    );
    s.set_features("t", on).unwrap();
    present(&s, "x")
}

#[test]
fn a_single_feature_name() {
    assert!(holds("e-name-1", "f", &["f"]));
    assert!(!holds("e-name-0", "f", &["g"]));
}

#[test]
fn not() {
    assert!(holds("e-not-1", "not f", &["g"]));
    assert!(!holds("e-not-0", "not f", &["f"]));
    assert!(holds("e-not-not", "not not f", &["f"]));
}

#[test]
fn and() {
    assert!(holds("e-and-1", "f and g", &["f", "g"]));
    assert!(!holds("e-and-0", "f and g", &["f"]));
}

#[test]
fn or() {
    assert!(holds("e-or-1", "f or g", &["g"]));
    assert!(!holds("e-or-0", "f or g", &["h"]));
}

#[test]
fn and_binds_tighter_than_or() {
    // f or (g and h)
    assert!(holds("e-prec-1", "f or g and h", &["f"]));
    assert!(!holds("e-prec-0", "f or g and h", &["g"]));
    // (f and g) or h
    assert!(holds("e-prec-2", "f and g or h", &["h"]));
}

#[test]
fn not_binds_tighter_than_and() {
    // (not f) and g
    assert!(holds("e-nand-1", "not f and g", &["g"]));
    assert!(!holds("e-nand-0", "not f and g", &["f", "g"]));
}

#[test]
fn parentheses_group() {
    assert!(holds("e-par-1", "(f or g) and h", &["g", "h"]));
    assert!(!holds("e-par-0", "(f or g) and h", &["g"]));
    assert!(holds("e-par-not", "not (f or g)", &["h"]));
    assert!(!holds("e-par-not0", "not (f or g)", &["g"]));
}

#[test]
fn several_if_feature_statements_must_all_hold() {
    let body = "  leaf x { if-feature f; if-feature g; type string; }";
    let mut s = load("multi", body);
    s.set_features("t", &["f"]).unwrap();
    assert!(!present(&s, "x"));
    s.set_features("t", &["f", "g"]).unwrap();
    assert!(present(&s, "x"));
}

// ---------------------------------------------------------------------------
// a feature's own if-feature
// ---------------------------------------------------------------------------

fn dependent_features(test: &str) -> SchemaSet {
    let f = write(
        test,
        "t",
        "module t { yang-version 1.1; namespace \"urn:t\"; prefix t;\n\
         feature base; feature extra { if-feature base; }\n\
         leaf x { if-feature extra; type string; } }",
    );
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap();
    s
}

#[test]
fn a_feature_is_on_only_if_the_features_it_needs_are_on() {
    let mut s = dependent_features("dep-off");
    s.set_features("t", &["extra"]).unwrap();
    let extra = s.features().iter().find(|f| f.name == "extra").unwrap();
    assert!(!extra.enabled, "extra needs base");
    assert!(!present(&s, "x"));
}

#[test]
fn a_feature_is_on_when_the_features_it_needs_are_on() {
    let mut s = dependent_features("dep-on");
    s.set_features("t", &["base", "extra"]).unwrap();
    assert!(s.features().iter().all(|f| f.enabled));
    assert!(present(&s, "x"));
}

// ---------------------------------------------------------------------------
// what a false condition removes
// ---------------------------------------------------------------------------

/// `body` has one node/definition guarded by `if-feature f`; `probe` says whether
/// it is in the schema.
fn guarded(test: &str, body: &str, probe: impl Fn(&SchemaSet) -> bool) {
    let mut s = load(test, body);
    assert!(probe(&s), "{test}: present when f is on");
    s.set_features("t", &["g"]).unwrap();
    assert!(!probe(&s), "{test}: gone when f is off");
}

#[test]
fn container() {
    guarded(
        "n-container",
        "  container c { if-feature f; leaf a { type string; } }",
        |s| present(s, "c"),
    );
}

#[test]
fn list() {
    guarded(
        "n-list",
        "  list l { if-feature f; key k; leaf k { type string; } }",
        |s| present(s, "l"),
    );
}

#[test]
fn leaf_list() {
    guarded(
        "n-ll",
        "  leaf-list l { if-feature f; type string; }",
        |s| present(s, "l"),
    );
}

#[test]
fn anydata() {
    guarded("n-anydata", "  anydata d { if-feature f; }", |s| {
        present(s, "d")
    });
}

#[test]
fn choice_and_case() {
    let body = "  choice ch { case a { if-feature f; leaf one { type string; } } case b { leaf two { type string; } } }";
    let mut s = load("n-case", body);
    let cases = |s: &SchemaSet| -> Vec<String> {
        s.roots()
            .iter()
            .find(|n| n.name == "ch")
            .unwrap()
            .children
            .iter()
            .map(|c| c.name.clone())
            .collect()
    };
    assert_eq!(cases(&s), ["a", "b"]);
    s.set_features("t", &["g"]).unwrap();
    assert_eq!(cases(&s), ["b"]);
}

#[test]
fn shorthand_case() {
    let body = "  choice ch { leaf one { if-feature f; type string; } leaf two { type string; } }";
    let mut s = load("n-short", body);
    let n = |s: &SchemaSet| {
        s.roots()
            .iter()
            .find(|n| n.name == "ch")
            .unwrap()
            .children
            .len()
    };
    assert_eq!(n(&s), 2);
    s.set_features("t", &["g"]).unwrap();
    assert_eq!(n(&s), 1);
}

#[test]
fn uses() {
    let body =
        "  grouping gr { leaf a { type string; } }\n  container c { uses gr { if-feature f; } }";
    let mut s = load("n-uses", body);
    let kids = |s: &SchemaSet| {
        s.roots()
            .iter()
            .find(|n| n.name == "c")
            .unwrap()
            .children
            .len()
    };
    assert_eq!(kids(&s), 1);
    s.set_features("t", &["g"]).unwrap();
    assert_eq!(kids(&s), 0);
}

#[test]
fn node_inside_a_grouping() {
    let body = "  grouping gr { leaf a { if-feature f; type string; } leaf b { type string; } }\n  container c { uses gr; }";
    let mut s = load("n-ingroup", body);
    let kids = |s: &SchemaSet| -> Vec<String> {
        s.roots()
            .iter()
            .find(|n| n.name == "c")
            .unwrap()
            .children
            .iter()
            .map(|n| n.name.clone())
            .collect()
    };
    assert_eq!(kids(&s), ["a", "b"]);
    s.set_features("t", &["g"]).unwrap();
    assert_eq!(kids(&s), ["b"]);
}

#[test]
fn augment() {
    let body = "  container c { leaf a { type string; } }\n  augment \"/c\" { if-feature f; leaf extra { type string; } }";
    let mut s = load("n-augment", body);
    let kids = |s: &SchemaSet| {
        s.roots()
            .iter()
            .find(|n| n.name == "c")
            .unwrap()
            .children
            .len()
    };
    assert_eq!(kids(&s), 2);
    s.set_features("t", &["g"]).unwrap();
    assert_eq!(kids(&s), 1);
}

#[test]
fn rpc() {
    let f = write("n-rpc", "t", &module("  rpc r { if-feature f; }"));
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap();
    assert_eq!(s.operations().len(), 1);
    s.set_features("t", &["g"]).unwrap();
    assert_eq!(s.operations().len(), 0);
}

/// A database with `body` loaded and only `on` of module `t` switched on.
fn db_with_features(test: &str, body: &str, on: &[&str]) -> Ydb {
    let f = write(test, "t", &module(body));
    let mut db = Ydb::new(test);
    db.load_yang(&f).unwrap();
    db.set_features("t", on).unwrap();
    db
}

const ENUM_BODY: &str = "  leaf l { type enumeration { enum a { if-feature f; } enum b; } }";
const BIT_BODY: &str = "  leaf l { type bits { bit a { if-feature f; } bit b; } }";
const IDENT_BODY: &str = "  identity base;\n  identity a { base base; if-feature f; }\n  \
     identity b { base base; }\n  leaf l { type identityref { base base; } }";

#[test]
fn enum_value_is_valid_when_its_feature_is_on() {
    let mut db = db_with_features("n-enum-on", ENUM_BODY, &["f"]);
    db.write("l: a\n").unwrap();
}

#[test]
fn enum_value_is_invalid_when_its_feature_is_off() {
    let mut db = db_with_features("n-enum-off", ENUM_BODY, &["g"]);
    assert!(db.write("l: a\n").is_err());
    db.write("l: b\n").unwrap();
}

#[test]
fn bit_is_valid_when_its_feature_is_on() {
    let mut db = db_with_features("n-bit-on", BIT_BODY, &["f"]);
    db.write("l: a\n").unwrap();
}

#[test]
fn bit_is_invalid_when_its_feature_is_off() {
    let mut db = db_with_features("n-bit-off", BIT_BODY, &["g"]);
    assert!(db.write("l: a\n").is_err());
    db.write("l: b\n").unwrap();
}

#[test]
fn identity_is_valid_when_its_feature_is_on() {
    let mut db = db_with_features("n-id-on", IDENT_BODY, &["f"]);
    db.write("l: a\n").unwrap();
}

#[test]
fn identity_is_invalid_when_its_feature_is_off() {
    let mut db = db_with_features("n-id-off", IDENT_BODY, &["g"]);
    assert!(db.write("l: a\n").is_err());
    db.write("l: b\n").unwrap();
}

#[test]
fn data_of_a_node_is_accepted_when_its_feature_is_on() {
    let mut db = db_with_features("d-on", "  leaf x { if-feature f; type string; }", &["f"]);
    db.write("x: 1\n").unwrap();
}

#[test]
fn data_of_a_removed_node_is_rejected() {
    let mut db = db_with_features("d-off", "  leaf x { if-feature f; type string; }", &["g"]);
    let e = db.write("x: 1\n").unwrap_err().to_string();
    assert!(e.contains("not defined"), "{e}");
}

// ---------------------------------------------------------------------------
// features of another module, and errors
// ---------------------------------------------------------------------------

#[test]
fn feature_of_an_imported_module_by_prefix() {
    let dep = write(
        "imp",
        "dep",
        "module dep { yang-version 1.1; namespace \"urn:d\"; prefix d; feature x; }",
    );
    let f = dep.with_file_name("t.yang");
    std::fs::write(
        &f,
        "module t { yang-version 1.1; namespace \"urn:t\"; prefix t; import dep { prefix d; }\n\
         leaf y { if-feature d:x; type string; } }",
    )
    .unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap();
    assert!(present(&s, "y"));
    s.set_features("dep", &[]).unwrap();
    assert!(!present(&s, "y"));
}

#[test]
fn unknown_feature_fails_a_strict_load() {
    let f = write(
        "unk",
        "t",
        &module("  leaf x { if-feature nope; type string; }"),
    );
    let r = SchemaSet::new().load_file(&f);
    assert!(
        matches!(r, Err(Error::Schema { line: 6, ref msg, .. }) if msg.contains("nope")),
        "{r:?}"
    );
}

#[test]
fn unknown_feature_is_a_warning_when_lenient_and_counts_as_off() {
    let f = write(
        "unk-len",
        "t",
        &module("  leaf x { if-feature nope; type string; }"),
    );
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    assert_eq!(s.warnings()[0].kind, WarningKind::UnknownFeature);
    assert_eq!(s.warnings()[0].kind.class(), WarningClass::Unresolved);
    assert!(!present(&s, "x"));
}

#[test]
fn unparsable_expression_fails_a_strict_load() {
    for (i, e) in ["f and", "(f", "f g", "and f", "not", ")"]
        .iter()
        .enumerate()
    {
        let f = write(
            &format!("bad-{i}"),
            "t",
            &module(&format!("  leaf x {{ if-feature \"{e}\"; type string; }}")),
        );
        let r = SchemaSet::new().load_file(&f);
        assert!(matches!(r, Err(Error::Schema { .. })), "{e:?}: {r:?}");
    }
}

#[test]
fn unparsable_expression_is_a_warning_when_lenient_and_counts_as_true() {
    let f = write(
        "bad-len",
        "t",
        &module("  leaf x { if-feature \"f and\"; type string; }"),
    );
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    assert_eq!(s.warnings()[0].kind, WarningKind::InvalidIfFeature);
    assert!(present(&s, "x"));
}

// ---------------------------------------------------------------------------
// `if-feature` in `refine` (RFC 7950 §7.13.2: "additional if-feature expressions")
// ---------------------------------------------------------------------------

/// The names of the children of the root `c`.
fn in_c(s: &SchemaSet) -> Vec<String> {
    s.roots()
        .iter()
        .find(|n| n.name == "c")
        .unwrap()
        .children
        .iter()
        .map(|c| c.name.clone())
        .collect()
}

const REFINED: &str = "  grouping gr { leaf a { type string; } leaf b { type string; } }\n  container c { uses gr { refine a { if-feature f; } } }";

#[test]
fn a_node_refined_with_if_feature_stays_when_the_feature_is_on() {
    let s = load("refine-on", REFINED);
    assert_eq!(in_c(&s), ["a", "b"]);
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
}

#[test]
fn a_node_refined_with_if_feature_is_left_out_when_the_feature_is_off() {
    let mut s = load("refine-off", REFINED);
    s.set_features("t", &["g"]).unwrap();
    assert_eq!(in_c(&s), ["b"]);
}

#[test]
fn the_if_feature_of_refine_adds_to_that_of_the_grouping() {
    let body = "  grouping gr { leaf a { if-feature g; type string; } }\n  container c { uses gr { refine a { if-feature f; } } }";
    let mut s = load("refine-and", body);
    assert_eq!(in_c(&s), ["a"]);
    s.set_features("t", &["g"]).unwrap();
    assert!(in_c(&s).is_empty(), "f is off");
    s.set_features("t", &["f"]).unwrap();
    assert!(in_c(&s).is_empty(), "g is off");
    s.set_features("t", &["f", "g"]).unwrap();
    assert_eq!(in_c(&s), ["a"]);
}

#[test]
fn a_refine_below_a_node_that_refine_left_out_gives_no_warning() {
    let body = "  grouping gr { container a { leaf x { type string; } } }\n  container c { uses gr { refine a { if-feature f; } refine a/x { if-feature g; } } }";
    let mut s = load("refine-below", body);
    s.set_features("t", &["g"]).unwrap();
    assert!(in_c(&s).is_empty());
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
}

#[test]
fn an_unknown_feature_in_refine_is_unresolved_and_counts_as_off() {
    let body = "  grouping gr { leaf a { type string; } }\n  container c { uses gr { refine a { if-feature nope; } } }";
    let f = write("refine-unk", "t", &module(body));
    assert!(SchemaSet::new().load_file(&f).is_err(), "strict load");
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    assert_eq!(s.warnings()[0].kind, WarningKind::UnknownFeature);
    assert!(in_c(&s).is_empty());
}

#[test]
fn a_refine_of_a_node_that_its_own_feature_left_out_is_not_an_error() {
    let body = "  grouping gr { leaf a { if-feature f; type string; } leaf b { type string; } }\n  container c { uses gr { refine a { description x; } } }";
    let mut s = load("refine-gone", body);
    s.set_features("t", &["g"]).unwrap();
    assert_eq!(in_c(&s), ["b"]);
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
}

#[test]
fn a_refine_of_a_node_that_is_not_in_the_grouping_is_still_an_error_with_a_feature_off() {
    let body = "  grouping gr { leaf a { if-feature f; type string; } }\n  container c { uses gr { refine z { description x; } } }";
    let f = write("refine-none", "t", &module(body));
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    s.set_features("t", &["g"]).unwrap();
    assert!(
        s.warnings()
            .iter()
            .any(|w| w.kind == WarningKind::RefineTargetNotFound),
        "{:?}",
        s.warnings()
    );
}

#[test]
fn data_of_a_node_that_refine_left_out_is_refused() {
    let f = write("refine-data", "t", &module(REFINED));
    let mut db = Ydb::new("d");
    db.load_yang(&f).unwrap();
    assert!(db.write("c: {a: x}\n").is_ok(), "f is on");
    let mut db = Ydb::new("d");
    db.load_yang(&f).unwrap();
    db.set_features("t", &["g"]).unwrap();
    assert!(db.write("c: {a: y}\n").is_err(), "`a` is not in the schema");
    assert!(db.write("c: {b: y}\n").is_ok());
}

#[test]
fn refine_without_if_feature_gives_no_warning() {
    let body = "  grouping gr { leaf a { type string; } }\n  container c { uses gr { refine a { description x; } } }";
    let f = write("refine-ok", "t", &module(body));
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap();
    assert!(s.warnings().is_empty());
}
