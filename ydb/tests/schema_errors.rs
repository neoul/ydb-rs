//! One test per way a YANG module can go wrong: syntax errors, load errors and
//! each kind of compile warning, in strict (default) and lenient mode.
//!
//! Modules are written to a fresh temp directory per test, so tests run in
//! parallel without sharing files.

use std::path::PathBuf;

use ydb::{Error, SchemaSet, Warning, WarningClass, WarningKind, Ydb};

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

/// Write `name.yang` into a directory unique to `test`.
fn write(test: &str, name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ydb-schema-errors-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("{name}.yang"));
    std::fs::write(&f, text).unwrap();
    f
}

/// Module `t` with `body` starting on line 5 (lines 1-4 are the header).
fn module(body: &str) -> String {
    format!("module t {{\n  namespace \"urn:t\";\n  prefix t;\n\n{body}\n}}\n")
}
const FIRST_BODY_LINE: usize = 5;

fn lenient() -> SchemaSet {
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s
}

fn schema_err(e: Error) -> (String, usize, String) {
    match e {
        Error::Schema { file, line, msg } => (file, line, msg),
        other => panic!("expected Error::Schema, got {other:?}"),
    }
}

/// `text` is rejected as a syntax error; returns (line, message).
fn syntax_error(test: &str, text: &str) -> (usize, String) {
    let f = write(test, "bad", text);
    let err = SchemaSet::new().load_file(&f).unwrap_err();
    assert!(
        err.to_string()
            .starts_with("schema operation-failed (bad_module): "),
        "{err}"
    );
    let (file, line, msg) = schema_err(err);
    assert!(file.ends_with("bad.yang"), "{file}");
    (line, msg)
}

/// The single warning `body` produces when the schema is lenient.
fn only_warning(test: &str, body: &str) -> Warning {
    let f = write(test, "t", &module(body));
    let mut s = lenient();
    s.load_file(&f).expect("lenient schemas always load");
    assert_eq!(s.warnings().len(), 1, "{:?}", s.warnings());
    s.warnings()[0].clone()
}

/// `body` has an unresolved problem: lenient loads and warns, strict refuses.
fn assert_unresolved(test: &str, body: &str, kind: WarningKind, line_offset: usize, what: &str) {
    let w = only_warning(test, body);
    let line = FIRST_BODY_LINE + line_offset;
    assert_eq!(w.kind, kind, "{w}");
    assert_eq!(w.kind.class(), WarningClass::Unresolved);
    assert_eq!((w.module.as_str(), w.line), ("t", line), "{w}");
    assert!(w.message.contains(what), "{w}");
    assert!(w.to_string().starts_with(&format!("t:{line}: ")), "{w}");

    // Strict (default) refuses to load and says where.
    let f = write(test, "t", &module(body));
    let (file, err_line, msg) = schema_err(SchemaSet::new().load_file(&f).unwrap_err());
    assert!(file.ends_with("t.yang"), "{file}");
    assert_eq!(err_line, line);
    assert!(msg.contains(what), "{msg}");
    assert!(msg.contains("set_lenient_schema"), "{msg}");
}

/// `body` only has a warning that does not change the schema's meaning:
/// strict loads it too.
fn assert_tolerated(test: &str, body: &str, kind: WarningKind, class: WarningClass) {
    let w = only_warning(test, body);
    assert_eq!(w.kind, kind, "{w}");
    assert_eq!(w.kind.class(), class);
    let f = write(test, "t", &module(body));
    let mut s = SchemaSet::new();
    s.load_file(&f).expect("strict must accept this warning");
    assert_eq!(s.warnings().len(), 1);
}

// ---------------------------------------------------------------------------
// syntax errors (Error::Schema)
// ---------------------------------------------------------------------------

#[test]
fn syntax_unterminated_block_comment() {
    let (line, msg) = syntax_error("comment", "module m { /* never closed\n");
    assert_eq!(msg, "unterminated comment");
    assert!(line >= 1);
}

#[test]
fn syntax_unterminated_double_quoted_string() {
    let (_, msg) = syntax_error("dq", "module m {\n  description \"no end;\n}\n");
    assert_eq!(msg, "unterminated string");
}

#[test]
fn syntax_unterminated_single_quoted_string() {
    let (_, msg) = syntax_error("sq", "module m {\n  description 'no end;\n}\n");
    assert_eq!(msg, "unterminated string");
}

#[test]
fn syntax_missing_closing_brace() {
    let (line, msg) = syntax_error("brace", "module m {\n  leaf x { }\n");
    assert_eq!(msg, "missing `}`");
    assert!(line >= 2, "reported at the end of input, line {line}");
}

#[test]
fn syntax_unexpected_closing_brace() {
    let (line, msg) = syntax_error("extra", "module m { }\n}\n");
    assert_eq!(msg, "unexpected `}`");
    assert_eq!(line, 2);
}

#[test]
fn syntax_missing_semicolon_or_brace_names_the_keyword() {
    let (line, msg) = syntax_error("semi", "module m {\n  leaf x type string;\n}\n");
    assert_eq!(msg, "expected `;` or `{` after `leaf`");
    assert_eq!(line, 2);
}

#[test]
fn syntax_plus_needs_a_quoted_string() {
    let (_, msg) = syntax_error("plus", "module m {\n  description \"a\" + b;\n}\n");
    assert_eq!(msg, "expected a quoted string after `+`");
}

#[test]
fn syntax_input_ends_after_keyword() {
    let (_, msg) = syntax_error("eof", "module m { leaf");
    assert_eq!(msg, "unexpected end of input");
}

#[test]
fn syntax_quoted_keyword_is_not_a_keyword() {
    let (_, msg) = syntax_error("kw", "module m {\n  \"leaf\" x;\n}\n");
    assert_eq!(msg, "expected a keyword");
}

#[test]
fn syntax_error_line_points_at_the_problem() {
    let (line, _) = syntax_error(
        "line",
        "module m {\n  leaf a;\n  leaf b;\n  leaf c d e;\n}\n",
    );
    assert_eq!(line, 4);
}

#[test]
fn file_without_module_or_submodule_has_line_zero() {
    let f = write("nomod", "empty", "// only a comment\n");
    let err = SchemaSet::new().load_file(&f).unwrap_err();
    assert_eq!(
        err.to_string(),
        format!(
            "schema operation-failed (bad_module): {}: no module or submodule statement",
            f.display()
        )
    );
    assert_eq!(schema_err(err).1, 0);
}

// ---------------------------------------------------------------------------
// load errors (ModuleNotFound, Io) and what a failed load leaves behind
// ---------------------------------------------------------------------------

#[test]
fn import_of_a_missing_module() {
    let f = write("imp", "t", &module("  import no-such-module { prefix x; }"));
    match SchemaSet::new().load_file(&f).unwrap_err() {
        Error::ModuleNotFound { name, search } => {
            assert_eq!(name, "no-such-module");
            assert!(
                search.contains("ydb-schema-errors"),
                "search path: {search}"
            );
        }
        other => panic!("expected ModuleNotFound, got {other:?}"),
    }
}

#[test]
fn include_of_a_missing_submodule() {
    let f = write("inc", "t", &module("  include no-such-submodule;"));
    let err = SchemaSet::new().load_file(&f).unwrap_err();
    assert!(
        matches!(&err, Error::ModuleNotFound { name, .. } if name == "no-such-submodule"),
        "{err:?}"
    );
}

#[test]
fn load_module_by_name_that_is_not_on_the_search_path() {
    let mut s = SchemaSet::new();
    s.add_search_path(std::env::temp_dir().join("ydb-schema-errors-empty-search-dir"));
    let err = s.load_module("nope").unwrap_err();
    assert!(
        matches!(&err, Error::ModuleNotFound { name, .. } if name == "nope"),
        "{err:?}"
    );
    assert!(err.to_string().contains("not found"), "{err}");
}

#[test]
fn loading_a_file_that_does_not_exist_is_an_io_error() {
    let err = SchemaSet::new()
        .load_file(std::env::temp_dir().join("ydb-schema-errors-no-such-file.yang"))
        .unwrap_err();
    assert!(matches!(err, Error::Io(_)), "{err:?}");
}

#[test]
fn failed_load_keeps_modules_and_leaves_no_source_behind() {
    let good = |n: &str| {
        let text =
            format!("module {n} {{ namespace \"urn:{n}\"; prefix p; leaf x {{ type string; }} }}");
        write("rollback", n, &text)
    };
    let mut s = SchemaSet::new();
    s.load_file(good("keep-me")).unwrap();

    let bad = write("rollback", "bad", &module("  container c { uses nope; }"));
    assert!(s.load_file(&bad).is_err());
    assert!(
        s.load_file(&bad).is_err(),
        "the same failure again, not a stale one"
    );
    let names: Vec<_> = s.modules().iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["keep-me"]);
    assert!(s.warnings().is_empty());

    // Nothing of the failed module is left, so later loads still work.
    s.load_file(good("and-me")).unwrap();
    assert_eq!(s.modules().len(), 2);
}

#[test]
fn failed_import_chain_is_rolled_back() {
    let dir_file = write(
        "chain",
        "a",
        "module a { namespace \"urn:a\"; prefix a; import b { prefix b; } }",
    );
    write(
        "chain",
        "b",
        "module b { namespace \"urn:b\"; prefix b; import missing { prefix m; } }",
    );
    let mut s = SchemaSet::new();
    let err = s.load_file(&dir_file).unwrap_err();
    assert!(
        matches!(&err, Error::ModuleNotFound { name, .. } if name == "missing"),
        "{err:?}"
    );
    assert!(s.modules().is_empty());
    // `a` and `b` were read before the failure and must be gone again.
    write(
        "chain",
        "missing",
        "module missing { namespace \"urn:m\"; prefix m; }",
    );
    s.load_file(&dir_file)
        .expect("loads once the import exists");
    assert_eq!(s.modules().len(), 3);
}

// ---------------------------------------------------------------------------
// unresolved references: strict fails, lenient warns
// ---------------------------------------------------------------------------

#[test]
fn unresolved_unknown_grouping() {
    assert_unresolved(
        "ug",
        "  container c {\n    uses nope;\n  }",
        WarningKind::UnknownGrouping,
        1,
        "unknown grouping `nope`",
    );
}

#[test]
fn unresolved_recursive_grouping() {
    assert_unresolved(
        "recursive",
        "  grouping g {\n    container c {\n      uses g;\n    }\n  }\n  uses g;",
        WarningKind::RecursiveGrouping,
        2,
        "grouping `g` uses itself",
    );
}

#[test]
fn recursion_through_another_grouping_is_found() {
    assert_unresolved(
        "mutual",
        "  grouping a { uses b; }\n  grouping b { uses a; }\n  uses a;",
        WarningKind::RecursiveGrouping,
        1,
        "grouping `a` uses itself",
    );
}

#[test]
fn a_grouping_that_uses_itself_twice_does_not_explode() {
    // Without recursion detection this expands 2^64 times.
    let f = write(
        "twice",
        "t",
        &module("  grouping g { uses g; uses g; }\n  uses g;"),
    );
    let mut s = lenient();
    s.load_file(&f).unwrap();
    assert!(s
        .warnings()
        .iter()
        .all(|w| w.kind == WarningKind::RecursiveGrouping));
    assert_eq!(s.warnings().len(), 2);
}

#[test]
fn unresolved_grouping_that_nests_too_deeply() {
    // 70 different groupings, each using the next: deep but not recursive.
    let mut body = String::from("  uses g0;\n");
    for i in 0..70 {
        body += &format!("  grouping g{i} {{ uses g{}; }}\n", i + 1);
    }
    body += "  grouping g70 { leaf end { type string; } }";
    let f = write("deep", "t", &module(&body));
    // Expansion recurses 64 levels; give it more room than a 2 MiB test thread
    // has in a debug build.
    let w = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let mut s = lenient();
            s.load_file(&f).unwrap();
            s.warnings().to_vec()
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(w.len(), 1, "{w:?}");
    assert_eq!(w[0].kind, WarningKind::GroupingTooDeep);
    assert_eq!(w[0].kind.class(), WarningClass::Unresolved);
}

#[test]
fn unresolved_refine_target() {
    assert_unresolved(
        "refine",
        "  grouping g { leaf a { type string; } }\n  container c {\n    uses g {\n      refine nope { default \"x\"; }\n    }\n  }",
        WarningKind::RefineTargetNotFound,
        3,
        "refine target `nope` not found",
    );
}

#[test]
fn unresolved_augment_target_in_a_module() {
    assert_unresolved(
        "augment",
        "  augment \"/t:nope\" {\n    leaf z { type string; }\n  }",
        WarningKind::AugmentTargetNotFound,
        0,
        "augment target `/t:nope` not found",
    );
}

#[test]
fn unresolved_augment_target_in_a_uses() {
    assert_unresolved(
        "uses-augment",
        "  grouping g { leaf a { type string; } }\n  container c {\n    uses g {\n      augment nope { leaf z { type string; } }\n    }\n  }",
        WarningKind::AugmentTargetNotFound,
        3,
        "augment target `nope` not found in grouping",
    );
}

#[test]
fn unresolved_type() {
    assert_unresolved(
        "type",
        "  leaf x {\n    type no-such-type;\n  }",
        WarningKind::UnknownType,
        1,
        "unknown type `no-such-type`; treated as string",
    );
}

#[test]
fn unresolved_range_bound() {
    assert_unresolved(
        "range",
        "  leaf x {\n    type uint8 { range \"a..b\"; }\n  }",
        WarningKind::InvalidRestriction,
        1,
        "bad range bound",
    );
}

#[test]
fn unresolved_length_bound() {
    assert_unresolved(
        "length",
        "  leaf x {\n    type string { length \"x\"; }\n  }",
        WarningKind::InvalidRestriction,
        1,
        "bad length bound",
    );
}

#[test]
fn unresolved_deviation_target() {
    // A target whose parent does not exist. (A missing top-level node is
    // removed silently: there is nothing to report it against.)
    assert_unresolved(
        "deviation",
        "  deviation \"/t:nope/t:x\" {\n    deviate not-supported;\n  }",
        WarningKind::DeviationTargetNotFound,
        0,
        "deviation target `/t:nope/t:x` not found",
    );
}

// ---------------------------------------------------------------------------
// warnings that do not fail a strict load
// ---------------------------------------------------------------------------

#[test]
fn an_extension_in_a_deviate_only_warns() {
    assert_tolerated(
        "deviate-ext",
        "  extension e { argument a; }\n  leaf x { type string; }\n  deviation \"/t:x\" {\n    deviate add { t:e \"v\"; }\n  }",
        WarningKind::DeviationIgnored,
        WarningClass::Unsupported,
    );
}

#[test]
fn a_deviate_that_breaks_a_rule_fails_a_strict_load() {
    let body = "  leaf x { type string; }\n  deviation \"/t:x\" {\n    deviate delete { default \"a\"; }\n  }";
    let w = only_warning("deviate-bad", body);
    assert_eq!(w.kind, WarningKind::InvalidDeviate, "{w}");
    assert_eq!(w.kind.class(), WarningClass::Conformance);
    assert!(
        w.message
            .contains("`deviate delete { default a; }` of `x`: the target has none, not `a`"),
        "{w}"
    );
    let f = write("deviate-bad", "t", &module(body));
    assert!(SchemaSet::new().load_file(&f).is_err());
}

#[test]
fn pattern_that_is_not_a_regex_is_kept_but_not_enforced() {
    assert_tolerated(
        "pattern",
        "  leaf x {\n    type string { pattern \"(\"; }\n  }",
        WarningKind::PatternNotEnforced,
        WarningClass::NotEnforced,
    );
}

#[test]
fn a_not_enforced_pattern_does_not_reject_values() {
    let f = write(
        "pattern-data",
        "t",
        &module("  leaf x { type string { pattern \"(\"; } }"),
    );
    let mut db = Ydb::new("pattern-data");
    db.load_yang(&f).unwrap();
    db.set(".x", "anything goes")
        .expect("an unchecked pattern must not reject");
}

// ---------------------------------------------------------------------------
// classification and switches
// ---------------------------------------------------------------------------

#[test]
fn every_warning_kind_has_the_class_the_docs_promise() {
    use WarningClass::*;
    use WarningKind::*;
    let table = [
        (UnknownGrouping, Unresolved),
        (RecursiveGrouping, Unresolved),
        (GroupingTooDeep, Unresolved),
        (RefineTargetNotFound, Unresolved),
        (AugmentTargetNotFound, Unresolved),
        (UnknownType, Unresolved),
        (InvalidXPath, Unresolved),
        (InvalidRestriction, Unresolved),
        (DeviationTargetNotFound, Unresolved),
        (DeviationIgnored, Unsupported),
        (InvalidDeviate, Conformance),
        (StatusReference, Conformance),
        (PatternNotEnforced, NotEnforced),
        (InvalidYangVersion, Conformance),
        (Yang11InYang10, Conformance),
        (ReservedName, Conformance),
        (ConditionOnKey, Conformance),
        (MixedVersionInclude, Conformance),
        (ImportOfNewerVersion, Conformance),
        (EnumNotSubset, Conformance),
        (InvalidEscape, Conformance),
        (QuoteInUnquoted, Conformance),
        (IllegalCharacter, Conformance),
        (CircularLeafref, Conformance),
        (UnknownFeature, Unresolved),
        (InvalidIfFeature, Unresolved),
        (RevisionNotLoaded, Unsupported),
        (InvalidStructure, Conformance),
        (StructureMustNotEnforced, NotEnforced),
    ];
    for (kind, class) in table {
        assert_eq!(kind.class(), class, "{kind:?}");
    }
}

#[test]
fn lenient_schema_loads_and_keeps_what_resolved() {
    let f = write(
        "lenient",
        "t",
        &module("  container c { uses nope; leaf ok { type string; } }"),
    );
    let mut s = lenient();
    s.load_file(&f).unwrap();
    assert_eq!(s.warnings().len(), 1);
    let c = s
        .roots()
        .iter()
        .find(|n| n.name == "c")
        .expect("container c");
    let kids: Vec<_> = c.children.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(
        kids,
        ["ok"],
        "the unresolved `uses` adds nothing, the rest stays"
    );
}

#[test]
fn strict_is_the_default_for_schema_set_and_ydb() {
    let f = write("default", "t", &module("  leaf x { type nosuchtype; }"));
    assert!(matches!(
        SchemaSet::new().load_file(&f),
        Err(Error::Schema { .. })
    ));

    let mut db = Ydb::new("default");
    assert!(matches!(db.load_yang(&f), Err(Error::Schema { .. })));
    db.set_lenient_schema(true);
    assert_eq!(db.load_yang(&f).unwrap(), "t");
    assert_eq!(
        db.schema().unwrap().warnings()[0].kind,
        WarningKind::UnknownType
    );
}

#[test]
fn set_lenient_schema_applies_to_later_loads_only() {
    let bad = write("later", "t", &module("  container c { uses nope; }"));
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    s.load_file(&bad).unwrap();
    s.set_lenient_schema(false);
    // Switching back to strict does not reload; the next load recompiles
    // everything and now fails because `t` is still unresolved.
    let other = write("later", "u", "module u { namespace \"urn:u\"; prefix u; }");
    assert!(matches!(s.load_file(&other), Err(Error::Schema { .. })));
    assert_eq!(s.modules().len(), 1, "the failed load changed nothing");
}

// ---------------------------------------------------------------------------
// path errors
// ---------------------------------------------------------------------------

#[test]
fn path_syntax_errors_are_invalid_path_and_structure_errors_are_path_mismatch() {
    let mut db = Ydb::new("paths");
    db.write("a: [1, 2]\n").unwrap();
    assert!(matches!(db.set(".a[", "1"), Err(Error::InvalidPath(_))));
    assert!(matches!(db.set(".a.x", "1"), Err(Error::PathMismatch(_))));
    assert!(matches!(db.set(".a[9]", "1"), Err(Error::PathMismatch(_))));
}

// ---------------------------------------------------------------------------
// a circular chain of leafrefs (RFC 7950 §9.9)
// ---------------------------------------------------------------------------

const CIRCLE: &str = "  container c {\n    leaf a { type leafref { path \"../b\"; } }\n    \
                      leaf b { type leafref { path \"../a\"; } }\n  }";

#[test]
fn a_circular_chain_of_leafrefs_is_refused() {
    for (test, body) in [
        ("circle-two", CIRCLE.to_owned()),
        (
            "circle-three",
            "  leaf a { type leafref { path \"../b\"; } }\n  \
             leaf b { type leafref { path \"/t:c\"; } }\n  \
             leaf c { type union { type uint8; type leafref { path \"../a\"; } } }"
                .to_owned(),
        ),
        (
            "circle-one",
            "  leaf a { type leafref { path \"../a\"; } }".to_owned(),
        ),
    ] {
        // a leafref in a union is YANG 1.1
        let text = module(&body).replace("prefix t;", "prefix t;\n  yang-version 1.1;");
        let f = write(test, "t", &text);
        let (_, _, msg) = schema_err(SchemaSet::new().load_file(&f).unwrap_err());
        assert!(msg.contains("circular chain of leafrefs"), "{test}: {msg}");
        assert!(msg.contains("/a"), "{test}: {msg}");
    }
}

#[test]
fn a_chain_of_leafrefs_that_ends_is_loaded() {
    let body = "  leaf a { type leafref { path \"../b\"; } }\n  \
                leaf b { type leafref { path \"../c\"; } }\n  \
                leaf c { type uint8; }\n  \
                leaf d { type leafref { path \"../c\"; } }";
    let f = write("chain", "t", &module(body));
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap();
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    let mut db = Ydb::new("chain");
    db.set_schema(s);
    db.write("a: 7\n").unwrap();
    assert!(db.write("a: many\n").is_err());
}

#[test]
fn a_lenient_schema_with_a_circular_chain_checks_a_value_without_a_crash() {
    let f = write("circle-lenient", "t", &module(CIRCLE));
    let mut s = lenient();
    s.load_file(&f).unwrap();
    let kinds: Vec<_> = s
        .warnings()
        .iter()
        .map(|w| (w.kind, w.kind.class()))
        .collect();
    // one warning for each leaf of the chain
    let one = (WarningKind::CircularLeafref, WarningClass::Conformance);
    assert_eq!(kinds, [one, one]);
    // the chain has no end, so the value has no type to check: it is accepted
    let mut db = Ydb::new("circle");
    db.set_schema(s);
    db.write("c: {a: x}\n").unwrap();
}
