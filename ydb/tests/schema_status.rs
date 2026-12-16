//! The `status` statement (RFC 7950 §7.21.2): the status of each schema node, and the
//! rule that a definition does not reference a definition of the same module whose
//! status is lower ("current" > "deprecated" > "obsolete").

use ydb::{SchemaSet, Status, WarningKind, Ydb};

fn write(test: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ydb-status-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
        std::fs::write(dir.join(format!("{name}.yang")), text).unwrap();
    }
    dir.join(format!("{}.yang", files[0].0))
}

/// Module `t` (YANG 1.1) with `body`.
fn module(body: &str) -> String {
    format!(
        "module t {{\n  yang-version 1.1;\n  namespace \"urn:t\";\n  prefix t;\n  feature f;\n{body}\n}}\n"
    )
}

/// The messages of the warnings `StatusReference` of a lenient load of `files`.
fn references(test: &str, files: &[(&str, &str)]) -> Vec<String> {
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(write(test, files)).unwrap();
    s.warnings()
        .iter()
        .filter(|w| w.kind == WarningKind::StatusReference)
        .map(|w| w.message.clone())
        .collect()
}

fn one(test: &str, body: &str) -> Vec<String> {
    references(test, &[("t", &module(body))])
}

#[test]
fn each_node_has_its_status() {
    let body = "  leaf a { type string; }\n  leaf b { status deprecated; type string; }\n  \
                leaf c { status obsolete; type string; }\n  leaf d { status current; type string; }";
    let mut s = SchemaSet::new();
    s.load_file(write("nodes", &[("t", &module(body))]))
        .unwrap();
    let status = |n: &str| s.roots().iter().find(|r| r.name == n).unwrap().status;
    assert_eq!(status("a"), Status::Current);
    assert_eq!(status("b"), Status::Deprecated);
    assert_eq!(status("c"), Status::Obsolete);
    assert_eq!(status("d"), Status::Current);
}

#[test]
fn an_obsolete_node_still_accepts_data() {
    let f = write(
        "obsolete-data",
        &[("t", &module("  leaf c { status obsolete; type uint8; }"))],
    );
    let mut d = Ydb::new("d");
    d.load_yang(&f).unwrap();
    assert!(d.write("c: 5\n").is_ok());
    assert!(d.write("c: 500\n").is_err(), "the type is still checked");
}

#[test]
fn a_current_node_that_uses_a_deprecated_typedef_is_reported() {
    let w = one(
        "cur-dep",
        "  typedef o { status deprecated; type string; }\n  leaf x { type o; }",
    );
    assert_eq!(w.len(), 1, "{w:?}");
    assert!(w[0].contains("typedef `o`"), "{w:?}");
}

#[test]
fn a_definition_may_reference_one_of_the_same_or_a_higher_status() {
    for body in [
        "  typedef o { status deprecated; type string; }\n  leaf x { status deprecated; type o; }",
        "  typedef o { type string; }\n  leaf x { status obsolete; type o; }",
        "  typedef o { status obsolete; type string; }\n  leaf x { status obsolete; type t:o; }",
    ] {
        assert!(one("same", body).is_empty(), "{body}");
    }
}

#[test]
fn a_deprecated_node_that_uses_an_obsolete_typedef_is_reported() {
    let w = one(
        "dep-obs",
        "  typedef o { status obsolete; type string; }\n  leaf x { status deprecated; type t:o; }",
    );
    assert_eq!(w.len(), 1, "{w:?}");
}

#[test]
fn groupings_identities_and_features_are_references_too() {
    let body = "  grouping g { status obsolete; leaf a { type string; } }\n  \
                identity base1 { status deprecated; }\n  identity i { base base1; }\n  \
                feature old { status obsolete; }\n  \
                container c { uses g; leaf l { if-feature \"f and old\"; type string; } }";
    let w = one("kinds", body);
    assert_eq!(w.len(), 3, "{w:?}");
    for what in ["grouping `g`", "identity `base1`", "feature `old`"] {
        assert!(w.iter().any(|m| m.contains(what)), "{what}: {w:?}");
    }
}

#[test]
fn a_node_inside_a_deprecated_node_has_its_status_for_the_rule() {
    let body = "  typedef o { status deprecated; type string; }\n  \
                container c { status deprecated; leaf x { type o; } }";
    assert!(one("inherit", body).is_empty());
}

#[test]
fn a_reference_to_another_module_is_not_checked() {
    let other = "module o {\n  yang-version 1.1;\n  namespace \"urn:o\";\n  prefix o;\n  \
                 typedef old { status obsolete; type string; }\n}\n";
    let body = "  import o { prefix o; }\n  leaf x { type o:old; }";
    assert!(references("other", &[("t", &module(body)), ("o", other)]).is_empty());
}

#[test]
fn a_submodule_is_part_of_the_same_module() {
    let sub = "submodule ts {\n  yang-version 1.1;\n  belongs-to t { prefix t; }\n  \
               typedef old { status obsolete; type string; }\n}\n";
    let body = "  include ts;\n  leaf x { type old; }";
    let w = references("submodule", &[("t", &module(body)), ("ts", sub)]);
    assert_eq!(w.len(), 1, "{w:?}");
}

#[test]
fn the_rule_fails_a_strict_load() {
    let body = "  typedef o { status deprecated; type string; }\n  leaf x { type o; }";
    let f = write("strict", &[("t", &module(body))]);
    assert!(SchemaSet::new().load_file(&f).is_err());
    assert_eq!(
        WarningKind::StatusReference.class(),
        ydb::WarningClass::Conformance
    );
}
