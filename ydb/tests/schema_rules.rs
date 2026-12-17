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
// `when` and `mandatory` / `min-elements` / mandatory choice (RFC 7950 §8.1: not
// required while the node or an ancestor has a `when` that is false; see also
// `schema_constraints.rs`, where the condition is both true and false)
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
    choice ch { when \"kind = 'x'\"; mandatory true; leaf a { type string; } leaf b { type string; } } }";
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
        db.schema().is_none_or(|s| s.modules().is_empty()),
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

// ---------------------------------------------------------------------------
// Version-specific rules. Each rule has: the 1.1 construct in a 1.0 module is
// reported (and fails a strict load), the same construct in a 1.1 module is
// accepted, and the 1.0 way of writing it is accepted in a 1.0 module.
// ---------------------------------------------------------------------------

fn versioned(version: &str, body: &str) -> String {
    format!(
        "module t {{\n  yang-version {version};\n  namespace \"urn:t\";\n  prefix t;\n{body}\n}}\n"
    )
}

/// Load `text` leniently and return the warnings of kind `kind`.
fn kinds_of(test: &str, text: &str) -> Vec<(WarningKind, usize)> {
    let f = write(test, "t", text);
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap_or_else(|e| panic!("{e}\n{text}"));
    s.warnings().iter().map(|w| (w.kind, w.line)).collect()
}

macro_rules! rule_1_1_only {
    ($name:ident, $kind:expr, $line:expr, $new:expr, $old:expr) => {
        mod $name {
            use super::*;
            const NAME: &str = stringify!($name);

            #[test]
            fn reported_in_a_1_0_module() {
                let got = kinds_of(&format!("{NAME}-bad"), &versioned("1", $new));
                assert_eq!(got, [($kind, $line)]);
            }

            #[test]
            fn fails_a_strict_load_of_a_1_0_module() {
                let f = write(&format!("{NAME}-strict"), "t", &versioned("1", $new));
                assert!(matches!(
                    Ydb::new(NAME).load_yang(&f),
                    Err(Error::Schema { line, .. }) if line == $line
                ));
            }

            #[test]
            fn accepted_in_a_1_1_module() {
                let got = kinds_of(&format!("{NAME}-11"), &versioned("1.1", $new));
                assert_eq!(got, []);
            }

            #[test]
            fn the_1_0_way_is_accepted_in_a_1_0_module() {
                let got = kinds_of(&format!("{NAME}-old"), &versioned("1", $old));
                assert_eq!(got, []);
            }
        }
    };
}

// The body starts on line 5; every body below is one line.
rule_1_1_only!(
    action,
    WarningKind::Yang11InYang10,
    5,
    "  container c { action a { } }",
    "  container c { leaf x { type string; } }"
);
rule_1_1_only!(
    anydata,
    WarningKind::Yang11InYang10,
    5,
    "  anydata blob;",
    "  anyxml blob;"
);
rule_1_1_only!(
    notification_in_data_node,
    WarningKind::Yang11InYang10,
    5,
    "  container c { notification n { } }",
    "  notification n { }"
);
rule_1_1_only!(
    pattern_modifier,
    WarningKind::Yang11InYang10,
    5,
    "  leaf l { type string { pattern \"a\" { modifier invert-match; } } }",
    "  leaf l { type string { pattern \"a\"; } }"
);
rule_1_1_only!(
    if_feature_in_enum,
    WarningKind::Yang11InYang10,
    5,
    "  feature f; leaf l { type enumeration { enum a { if-feature f; } } }",
    "  feature f; leaf l { type enumeration { enum a; } }"
);
rule_1_1_only!(
    if_feature_expression,
    WarningKind::Yang11InYang10,
    5,
    "  feature f; feature g; leaf l { if-feature \"f and g\"; type string; }",
    "  feature f; feature g; leaf l { if-feature f; type string; }"
);
rule_1_1_only!(
    identity_with_two_bases,
    WarningKind::Yang11InYang10,
    5,
    "  identity b1; identity b2; identity d { base b1; base b2; }",
    "  identity b1; identity b2; identity d { base b1; }"
);
rule_1_1_only!(
    must_in_input,
    WarningKind::Yang11InYang10,
    5,
    "  rpc r { input { must \"true()\"; leaf x { type string; } } }",
    "  rpc r { input { leaf x { type string; } } }"
);
rule_1_1_only!(
    require_instance_in_leafref,
    WarningKind::Yang11InYang10,
    5,
    "  leaf a { type string; } leaf r { type leafref { path \"../a\"; require-instance false; } }",
    "  leaf a { type string; } leaf r { type leafref { path \"../a\"; } }"
);
rule_1_1_only!(
    choice_as_shorthand_case,
    WarningKind::Yang11InYang10,
    5,
    "  choice c1 { choice c2 { leaf a { type string; } } }",
    "  choice c1 { case x { choice c2 { leaf a { type string; } } } }"
);
rule_1_1_only!(
    leaf_list_default,
    WarningKind::Yang11InYang10,
    5,
    "  leaf-list l { type string; default a; }",
    "  leaf-list l { type string; }"
);

// `xml` names are the other way around: illegal in 1.0, allowed in 1.1.
rule_1_1_only!(
    xml_prefixed_name,
    WarningKind::ReservedName,
    5,
    "  container XmlThing { leaf x { type string; } }",
    "  container thing { leaf x { type string; } }"
);

// RFC 6020 section 12: each statement whose argument is an identifier, also `bit` and
// `argument`.
rule_1_1_only!(
    xml_prefixed_bit,
    WarningKind::ReservedName,
    5,
    "  leaf l { type bits { bit xmlFlag; } }",
    "  leaf l { type bits { bit flag; } }"
);
rule_1_1_only!(
    xml_prefixed_argument,
    WarningKind::ReservedName,
    5,
    "  extension e { argument xmlArg; }",
    "  extension e { argument arg; }"
);
// The module name and its prefix are identifiers too.
#[test]
fn an_xml_module_name_and_prefix_are_reported_in_a_1_0_module_only() {
    for (version, expect) in [("1", vec![1usize, 4]), ("1.1", vec![])] {
        let text = format!(
            "module xmlm {{\n  yang-version {version};\n  namespace \"urn:x\";\n  prefix xmlp;\n}}\n"
        );
        let f = write(&format!("xml-module-{version}"), "xmlm", &text);
        let mut s = SchemaSet::new();
        s.set_lenient_schema(true);
        s.load_file(&f).unwrap();
        let lines: Vec<usize> = s
            .warnings()
            .iter()
            .filter(|w| w.kind == WarningKind::ReservedName)
            .map(|w| w.line)
            .collect();
        assert_eq!(lines, expect, "yang-version {version}");
    }
}

// RFC 6020 section 9.10.2: one `base` in an identityref of YANG 1.0. RFC 7950 9.10.2: at
// least one.
rule_1_1_only!(
    identityref_with_two_bases,
    WarningKind::Yang11InYang10,
    5,
    "  identity b1; identity b2; leaf l { type identityref { base b1; base b2; } }",
    "  identity b1; identity b2; leaf l { type identityref { base b1; } }"
);

// `description` in `import`/`include` needs a second module.
#[test]
fn description_in_import_is_reported_in_a_1_0_module_only() {
    for (version, expect) in [("1", 1usize), ("1.1", 0)] {
        let test = format!("imp-desc-{version}");
        let dep = write(
            &test,
            "dep",
            "module dep { namespace \"urn:d\"; prefix d; }",
        );
        let f = dep.with_file_name("t.yang");
        std::fs::write(
            &f,
            versioned(version, "  import dep { prefix d; description \"why\"; }"),
        )
        .unwrap();
        let mut s = SchemaSet::new();
        s.set_lenient_schema(true);
        s.load_file(&dep).unwrap();
        s.load_file(&f).unwrap();
        let n = s
            .warnings()
            .iter()
            .filter(|w| w.kind == WarningKind::Yang11InYang10)
            .count();
        assert_eq!(n, expect, "yang-version {version}");
    }
}

// when / if-feature on a list key: illegal in 1.1, fine in 1.0.
#[test]
fn when_on_a_list_key_is_reported_in_a_1_1_module() {
    let body = "  list l { key k; leaf k { type string; when \"true()\"; } }";
    let got = kinds_of("key-when-11", &versioned("1.1", body));
    assert_eq!(got, [(WarningKind::ConditionOnKey, 5)]);
}

#[test]
fn if_feature_on_a_list_key_is_reported_in_a_1_1_module() {
    let body = "  feature f; list l { key k; leaf k { type string; if-feature f; } }";
    let got = kinds_of("key-iff-11", &versioned("1.1", body));
    assert_eq!(got, [(WarningKind::ConditionOnKey, 5)]);
}

// RFC 7950 7.8.2: a key leaf can come from a grouping. 7.20.2 and 7.21.5 apply to it too.
#[test]
fn when_on_a_list_key_from_a_grouping_is_reported_in_a_1_1_module() {
    let body =
        "  grouping g { leaf k { type string; when \"true()\"; } } list l { key k; uses g; }";
    let got = kinds_of("key-grp-when-11", &versioned("1.1", body));
    assert_eq!(got, [(WarningKind::ConditionOnKey, 5)]);
}

#[test]
fn if_feature_on_a_list_key_from_a_nested_grouping_is_reported_in_a_1_1_module() {
    let body = "  feature f; grouping h { leaf k { type string; if-feature f; } } \
                grouping g { uses h; } list l { key k; uses g; }";
    let got = kinds_of("key-grp-iff-11", &versioned("1.1", body));
    assert_eq!(got, [(WarningKind::ConditionOnKey, 5)]);
}

#[test]
fn when_on_the_uses_of_a_list_key_is_reported_in_a_1_1_module() {
    let body =
        "  grouping g { leaf k { type string; } } list l { key k; uses g { when \"true()\"; } }";
    let got = kinds_of("key-uses-when-11", &versioned("1.1", body));
    assert_eq!(got, [(WarningKind::ConditionOnKey, 5)]);
}

#[test]
fn a_list_key_from_a_grouping_without_conditions_is_accepted_in_a_1_1_module() {
    let body = "  grouping g { leaf k { type string; } leaf v { type string; when \"true()\"; } } \
                list l { key k; uses g; }";
    assert_eq!(kinds_of("key-grp-ok-11", &versioned("1.1", body)), []);
}

#[test]
fn when_on_a_list_key_is_accepted_in_a_1_0_module() {
    let body = "  list l { key k; leaf k { type string; when \"true()\"; } }";
    assert_eq!(kinds_of("key-when-10", &versioned("1", body)), []);
}

#[test]
fn when_on_a_non_key_leaf_is_accepted_in_a_1_1_module() {
    let body =
        "  list l { key k; leaf k { type string; } leaf v { type string; when \"true()\"; } }";
    assert_eq!(kinds_of("key-nonkey-11", &versioned("1.1", body)), []);
}

#[test]
fn when_on_a_list_key_fails_a_strict_1_1_load() {
    let body = "  list l { key k; leaf k { type string; when \"true()\"; } }";
    let f = write("key-strict", "t", &versioned("1.1", body));
    assert!(matches!(
        Ydb::new("key-strict").load_yang(&f),
        Err(Error::Schema { .. })
    ));
}

// RFC 7950 §12: include must not mix versions.
fn include_pair(test: &str, module_version: &str, sub_version: &str) -> Vec<WarningKind> {
    let f = write(test, "t", &versioned(module_version, "  include s;"));
    std::fs::write(
        f.with_file_name("s.yang"),
        format!(
            "submodule s {{ yang-version {sub_version}; belongs-to t {{ prefix t; }} leaf x {{ type string; }} }}"
        ),
    )
    .unwrap();
    let mut set = SchemaSet::new();
    set.set_lenient_schema(true);
    set.load_file(&f).unwrap();
    set.warnings().iter().map(|w| w.kind).collect()
}

#[test]
fn a_1_1_module_including_a_1_0_submodule_is_reported() {
    assert_eq!(
        include_pair("inc-a", "1.1", "1"),
        [WarningKind::MixedVersionInclude]
    );
}

#[test]
fn a_1_0_module_including_a_1_1_submodule_is_reported() {
    assert_eq!(
        include_pair("inc-b", "1", "1.1"),
        [WarningKind::MixedVersionInclude]
    );
}

#[test]
fn matching_versions_of_module_and_submodule_are_accepted() {
    assert_eq!(include_pair("inc-c", "1.1", "1.1"), []);
    assert_eq!(include_pair("inc-d", "1", "1"), []);
}

// RFC 7950 §12: a 1.0 module must not import a 1.1 module by revision.
fn import_pair(
    test: &str,
    importer: &str,
    dep_version: &str,
    by_revision: bool,
) -> Vec<WarningKind> {
    let dep = write(
        test,
        "dep",
        &format!(
            "module dep {{ yang-version {dep_version}; namespace \"urn:d\"; prefix d; revision 2020-01-01; }}"
        ),
    );
    let rev = if by_revision {
        " revision-date 2020-01-01;"
    } else {
        ""
    };
    let f = dep.with_file_name("t.yang");
    std::fs::write(
        &f,
        versioned(importer, &format!("  import dep {{ prefix d;{rev} }}")),
    )
    .unwrap();
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&dep).unwrap();
    s.load_file(&f).unwrap();
    s.warnings().iter().map(|w| w.kind).collect()
}

#[test]
fn a_1_0_module_importing_a_1_1_module_by_revision_is_reported() {
    assert_eq!(
        import_pair("imp-a", "1", "1.1", true),
        [WarningKind::ImportOfNewerVersion]
    );
}

#[test]
fn a_1_0_module_importing_a_1_1_module_without_revision_is_accepted() {
    assert_eq!(import_pair("imp-b", "1", "1.1", false), []);
}

#[test]
fn a_1_1_module_importing_a_1_0_module_by_revision_is_accepted() {
    assert_eq!(import_pair("imp-c", "1.1", "1", true), []);
}

#[test]
fn a_1_0_module_importing_a_1_0_module_by_revision_is_accepted() {
    assert_eq!(import_pair("imp-d", "1", "1", true), []);
}

// RFC 7950 §7.1.5, §5.6.5: an import by revision wants that revision. ydb-rs keeps one
// revision of each module, so another revision that is already loaded is used.
const DEP_OLD: &str = "module dep { yang-version 1.1; namespace \"urn:d\"; prefix d;
  revision 2015-01-01; typedef small { type uint8 { range \"0..10\"; } } }";
const DEP_NEW: &str = "module dep { yang-version 1.1; namespace \"urn:d\"; prefix d;
  revision 2016-01-01; revision 2015-01-01; typedef small { type uint8 { range \"0..100\"; } } }";

/// The warnings after loading `first` and then `second`, each of which imports `dep`
/// by the revision that it names.
fn revisions(test: &str, first: &str, second: &str) -> Vec<(WarningKind, WarningClass, String)> {
    write(test, "dep@2015-01-01", DEP_OLD);
    write(test, "dep@2016-01-01", DEP_NEW);
    let importer = |name: &str, rev: &str| {
        let text = format!(
            "module {name} {{ yang-version 1.1; namespace \"urn:{name}\"; prefix {name};
  import dep {{ prefix d; revision-date {rev}; }}
  leaf {name}v {{ type d:small; }} }}"
        );
        write(test, name, &text)
    };
    let a = importer("a", first);
    let b = importer("b", second);
    let mut s = SchemaSet::new();
    s.load_file(&a).unwrap();
    s.load_file(&b).unwrap();
    s.warnings()
        .iter()
        .map(|w| (w.kind, w.kind.class(), w.to_string()))
        .collect()
}

#[test]
fn imports_of_the_revision_that_is_loaded_are_accepted() {
    assert_eq!(revisions("rev-same", "2016-01-01", "2016-01-01"), []);
}

#[test]
fn an_import_of_a_revision_that_is_not_loaded_is_reported() {
    let w = revisions("rev-other", "2015-01-01", "2016-01-01");
    assert_eq!(w.len(), 1, "{w:?}");
    let (kind, class, text) = &w[0];
    assert_eq!(*kind, WarningKind::RevisionNotLoaded);
    // the load does not fail: the module works, with the other revision
    assert_eq!(*class, WarningClass::Unsupported);
    assert!(
        text.starts_with("b:") && text.contains("2016-01-01") && text.contains("2015-01-01"),
        "{text}"
    );
}

// ---------------------------------------------------------------------------
// Rules that need a resolved type: enum/bits subtyping (§9.6, §9.7), `empty` and
// `leafref` in a union, `empty` in a key.
// ---------------------------------------------------------------------------

const ENUM_BASE: &str =
    "typedef e { type enumeration { enum a; enum b; enum c; } } typedef f { type bits { bit x; bit y; } }";

#[test]
fn enum_subset_is_accepted_in_a_1_1_module() {
    let body = format!("  {ENUM_BASE} leaf l {{ type e {{ enum a; enum b; }} }}");
    assert_eq!(kinds_of("enum-ok", &versioned("1.1", &body)), []);
}

#[test]
fn enum_not_in_the_base_is_reported() {
    let body = format!("  {ENUM_BASE} leaf l {{ type e {{ enum a; enum z; }} }}");
    assert_eq!(
        kinds_of("enum-bad", &versioned("1.1", &body)),
        [(WarningKind::EnumNotSubset, 5)]
    );
}

#[test]
fn bits_subset_is_accepted_and_foreign_bit_is_reported() {
    let ok = format!("  {ENUM_BASE} leaf l {{ type f {{ bit x; }} }}");
    assert_eq!(kinds_of("bits-ok", &versioned("1.1", &ok)), []);
    let bad = format!("  {ENUM_BASE} leaf l {{ type f {{ bit x; bit q; }} }}");
    assert_eq!(
        kinds_of("bits-bad", &versioned("1.1", &bad)),
        [(WarningKind::EnumNotSubset, 5)]
    );
}

#[test]
fn restricting_an_enumeration_is_reported_in_a_1_0_module() {
    let body = format!("  {ENUM_BASE} leaf l {{ type e {{ enum a; }} }}");
    assert_eq!(
        kinds_of("enum-10", &versioned("1", &body)),
        [(WarningKind::Yang11InYang10, 5)]
    );
}

#[test]
fn defining_an_enumeration_is_accepted_in_a_1_0_module() {
    let body = format!("  {ENUM_BASE} leaf l {{ type e; }}");
    assert_eq!(kinds_of("enum-def-10", &versioned("1", &body)), []);
}

rule_1_1_only!(
    empty_in_a_union,
    WarningKind::Yang11InYang10,
    5,
    "  leaf l { type union { type empty; type string; } }",
    "  leaf l { type union { type string; type uint8; } }"
);
rule_1_1_only!(
    leafref_in_a_union,
    WarningKind::Yang11InYang10,
    5,
    "  leaf a { type string; } leaf l { type union { type leafref { path \"../a\"; } type uint8; } }",
    "  leaf a { type string; } leaf l { type union { type string; type uint8; } }"
);
rule_1_1_only!(
    empty_key,
    WarningKind::Yang11InYang10,
    5,
    "  list l { key k; leaf k { type empty; } }",
    "  list l { key k; leaf k { type string; } }"
);

// ---------------------------------------------------------------------------
// Submodule scope (RFC 7950 §1.1 bb): in 1.1 a submodule sees every submodule of
// its module without `include`; a submodule included only by a submodule still
// belongs to the module.
// ---------------------------------------------------------------------------

fn write_sub(f: &std::path::Path, name: &str, text: &str) {
    std::fs::write(f.with_file_name(format!("{name}.yang")), text).unwrap();
}

#[test]
fn submodule_included_only_by_another_submodule_is_part_of_the_module() {
    let f = write("sub-nested", "t", &versioned("1", "  include s1;"));
    write_sub(
        &f,
        "s1",
        "submodule s1 { belongs-to t { prefix t; } include s2; leaf one { type string; } }",
    );
    write_sub(
        &f,
        "s2",
        "submodule s2 { belongs-to t { prefix t; } leaf two { type string; } }",
    );
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap();
    let names: Vec<&str> = s.roots().iter().map(|n| n.name.as_str()).collect();
    assert!(
        names.contains(&"one") && names.contains(&"two"),
        "{names:?}"
    );
}

#[test]
fn nested_include_that_is_missing_fails_the_load() {
    let f = write("sub-missing", "t", &versioned("1", "  include s1;"));
    write_sub(
        &f,
        "s1",
        "submodule s1 { belongs-to t { prefix t; } include nope; leaf one { type string; } }",
    );
    assert!(Ydb::new("sub-missing").load_yang(&f).is_err());
}

// RFC 7950 7.1.4: the prefix of an import is scoped to the module or submodule that
// imports. Two submodules can use one prefix for two modules.
#[test]
fn each_submodule_has_its_own_prefixes() {
    let f = write(
        "sub-prefix",
        "t",
        &versioned("1.1", "  include s1; include s2;"),
    );
    write_sub(
        &f,
        "a",
        "module a { yang-version 1.1; namespace \"urn:a\"; prefix a; \
         typedef ta { type int8; } grouping ga { leaf from-a { type string; } } }",
    );
    write_sub(
        &f,
        "b",
        "module b { yang-version 1.1; namespace \"urn:b\"; prefix b; \
         typedef tb { type boolean; } grouping gb { leaf from-b { type string; } } }",
    );
    write_sub(
        &f,
        "s1",
        "submodule s1 { yang-version 1.1; belongs-to t { prefix t; } import a { prefix x; } \
         leaf la { type x:ta; } container ca { uses x:ga; } }",
    );
    write_sub(
        &f,
        "s2",
        "submodule s2 { yang-version 1.1; belongs-to t { prefix t; } import b { prefix x; } \
         leaf lb { type x:tb; } container cb { uses x:gb; } }",
    );
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap_or_else(|e| panic!("{e}"));
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    let child = |c: &str| {
        let n = s.roots().iter().find(|n| n.name == c).unwrap();
        n.children
            .iter()
            .map(|n| n.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(child("ca"), ["from-a"]);
    assert_eq!(child("cb"), ["from-b"]);
}

#[test]
fn a_prefix_of_another_submodule_is_unknown() {
    let f = write(
        "sub-prefix-bad",
        "t",
        &versioned("1.1", "  include s1; include s2;"),
    );
    write_sub(
        &f,
        "a",
        "module a { yang-version 1.1; namespace \"urn:a\"; prefix a; typedef ta { type int8; } }",
    );
    write_sub(
        &f,
        "s1",
        "submodule s1 { yang-version 1.1; belongs-to t { prefix t; } import a { prefix x; } }",
    );
    // s2 has no import with the prefix x
    write_sub(
        &f,
        "s2",
        "submodule s2 { yang-version 1.1; belongs-to t { prefix t; } leaf lb { type x:ta; } }",
    );
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&f).unwrap();
    let kinds: Vec<WarningKind> = s.warnings().iter().map(|w| w.kind).collect();
    assert_eq!(kinds, [WarningKind::UnknownType], "{:?}", s.warnings());
}

#[test]
fn submodule_uses_a_grouping_of_a_sibling_submodule_without_include() {
    let f = write(
        "sub-sibling",
        "t",
        &versioned("1.1", "  include s1; include s2;"),
    );
    write_sub(
        &f,
        "s1",
        "submodule s1 { yang-version 1.1; belongs-to t { prefix t; } container c { uses g; } }",
    );
    write_sub(&f, "s2", "submodule s2 { yang-version 1.1; belongs-to t { prefix t; } grouping g { leaf x { type string; } } }");
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    let c = s.roots().iter().find(|n| n.name == "c").unwrap();
    assert_eq!(c.children.len(), 1);
}

#[test]
fn grouping_that_no_submodule_defines_is_unresolved() {
    let f = write("sub-nogroup", "t", &versioned("1.1", "  include s1;"));
    write_sub(
        &f,
        "s1",
        "submodule s1 { yang-version 1.1; belongs-to t { prefix t; } container c { uses g; } }",
    );
    assert!(matches!(
        Ydb::new("sub-nogroup").load_yang(&f),
        Err(Error::Schema { .. })
    ));
}

// ---------------------------------------------------------------------------
// Lexical rules of YANG 1.1 (RFC 7950 §6, §6.1.3): reported in a 1.1 module, not in
// a 1.0 module, and the string rule for data (§9.4).
// ---------------------------------------------------------------------------

/// Rule of the form: `$bad` is reported as `$kind` on line 5 in a 1.1 module and
/// fails a strict load; the same text in a 1.0 module loads without warnings.
macro_rules! lexical_rule {
    ($name:ident, $kind:expr, $bad:expr) => {
        mod $name {
            use super::*;
            const NAME: &str = stringify!($name);

            #[test]
            fn reported_in_a_1_1_module() {
                let got = kinds_of(&format!("{NAME}-11"), &versioned("1.1", $bad));
                assert_eq!(got, [($kind, 5)]);
            }

            #[test]
            fn fails_a_strict_load_of_a_1_1_module() {
                let f = write(&format!("{NAME}-strict"), "t", &versioned("1.1", $bad));
                assert!(matches!(
                    Ydb::new(NAME).load_yang(&f),
                    Err(Error::Schema { line: 5, .. })
                ));
            }

            #[test]
            fn accepted_in_a_1_0_module() {
                let got = kinds_of(&format!("{NAME}-10"), &versioned("1", $bad));
                assert_eq!(got, []);
            }
        }
    };
}

lexical_rule!(
    unknown_escape,
    WarningKind::InvalidEscape,
    "  leaf l { type string; description \"bad \\q escape\"; }"
);
lexical_rule!(
    quote_in_unquoted_string,
    WarningKind::QuoteInUnquoted,
    "  leaf l { type string; description it's; }"
);
lexical_rule!(
    control_character,
    WarningKind::IllegalCharacter,
    "  // \u{1}"
);
lexical_rule!(
    noncharacter_in_a_string,
    WarningKind::IllegalCharacter,
    "  leaf l { type string; description \"x\u{FFFF}\"; }"
);

#[test]
fn legal_escapes_and_quoted_strings_are_accepted_in_a_1_1_module() {
    let body = "  leaf l { type string; description \"a\\n\\t\\\"\\\\\" + 'it' + \"s\"; }";
    assert_eq!(kinds_of("lex-ok", &versioned("1.1", body)), []);
}

#[test]
fn backslash_in_an_unquoted_or_single_quoted_string_is_legal_in_1_1() {
    let body = "  leaf l { type string { pattern '\\d+'; } description a\\q; }";
    assert_eq!(kinds_of("lex-bs", &versioned("1.1", body)), []);
}

// §9.4: noncharacters are illegal in the built-in type `string` (1.1 only).
fn string_leaf_db(test: &str, version: &str) -> Ydb {
    db_with(test, &versioned(version, "  leaf s { type string; }"))
}

#[test]
fn noncharacter_in_string_data_is_rejected_for_a_1_1_leaf() {
    let mut db = string_leaf_db("nc-11-bad", "1.1");
    let r = db.write("s: \"a\\uFFFFb\"\n");
    match r {
        Err(Error::Constraint(i)) => {
            assert!(i.message.contains("noncharacter U+FFFF"), "{i}")
        }
        other => panic!("expected a validation error, got {other:?}"),
    }
}

#[test]
fn ordinary_unicode_in_string_data_is_accepted_for_a_1_1_leaf() {
    let mut db = string_leaf_db("nc-11-ok", "1.1");
    db.write("s: \"héllo 한국 \\U0001F600\"\n").unwrap();
    assert_eq!(issues(&db), Vec::<String>::new());
}

#[test]
fn noncharacter_in_string_data_is_accepted_for_a_1_0_leaf() {
    let mut db = string_leaf_db("nc-10", "1");
    db.write("s: \"a\\uFFFFb\"\n").unwrap();
    assert_eq!(issues(&db), Vec::<String>::new());
}

// RFC 7950 7.21.1: a refine of `config` follows the rule of each `config`.
fn refined_config(test: &str, body: &str) -> (bool, bool, bool) {
    let f = write(test, "t", &versioned("1.1", body));
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap_or_else(|e| panic!("{e}"));
    let top = s.roots().iter().find(|n| n.name == "s").unwrap();
    let c = top.children.iter().find(|n| n.name == "c").unwrap();
    (top.config, c.config, c.children[0].config)
}

#[test]
fn refine_config_false_makes_the_subtree_state_data() {
    let body = "  grouping g { container c { leaf x { type string; } } } \
                container s { uses g { refine c { config false; } } }";
    assert_eq!(refined_config("refine-false", body), (true, false, false));
}

#[test]
fn refine_config_true_below_state_data_stays_state_data() {
    let body = "  grouping g { container c { leaf x { type string; } } } \
                container s { config false; uses g { refine c { config true; } } }";
    assert_eq!(
        refined_config("refine-true-state", body),
        (false, false, false)
    );
}
