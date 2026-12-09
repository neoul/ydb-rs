//! `must`, `when` and the `mandatory` / `min-elements` exemption of RFC 7950
//! §8.1, checked by `validate()`. Every rule has a case that passes and one
//! that is reported.

use ydb::{SchemaSet, Ydb};

fn db(test: &str, body: &str, yaml: &str) -> Ydb {
    let dir = std::env::temp_dir().join(format!("ydb-cons-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("m.yang");
    let m = format!("module m {{ yang-version 1.1; namespace \"urn:m\"; prefix m;\n{body}\n}}");
    std::fs::write(&f, m).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap_or_else(|e| panic!("{e}"));
    let mut db = Ydb::new(test);
    db.set_schema(s);
    db.write(yaml).unwrap();
    db
}

fn issues(db: &Ydb) -> Vec<String> {
    db.validate()
        .iter()
        .map(|i| format!("{}: {}", i.path, i.message))
        .collect()
}

fn ok(db: &Ydb) {
    let i = issues(db);
    assert!(i.is_empty(), "expected valid, got {i:?}");
}

fn reported(db: &Ydb, needle: &str) {
    let i = issues(db);
    assert!(
        i.iter().any(|m| m.contains(needle)),
        "expected an issue containing `{needle}`, got {i:?}"
    );
}

// --- must ---------------------------------------------------------------------

const MUST: &str = "container c { leaf a { type uint8; } leaf b { type uint8; }
  must 'a <= b' { error-message \"a must not exceed b\"; } }";

#[test]
fn a_true_must_is_valid() {
    ok(&db("must-ok", MUST, "c: {a: 1, b: 2}\n"));
}

#[test]
fn a_false_must_is_reported_with_its_error_message() {
    let d = db("must-bad", MUST, "c: {a: 3, b: 2}\n");
    reported(&d, "a must not exceed b");
    assert!(issues(&d)[0].starts_with(".c:"), "{:?}", issues(&d));
}

#[test]
fn a_false_must_without_a_message_names_the_expression() {
    let d = db(
        "must-nomsg",
        "leaf x { type uint8; must '. > 5'; }",
        "x: 1\n",
    );
    reported(&d, "`must . > 5` is false");
    ok(&db(
        "must-nomsg2",
        "leaf x { type uint8; must '. > 5'; }",
        "x: 9\n",
    ));
}

#[test]
fn must_uses_current_and_checks_every_list_entry() {
    let body =
        "list l { key n; leaf n { type string; } leaf v { type uint8; must '. < ../../limit'; } }
                leaf limit { type uint8; }";
    ok(&db(
        "must-list",
        body,
        "limit: 10\nl:\n  - {n: a, v: 1}\n  - {n: b, v: 9}\n",
    ));
    let d = db(
        "must-list2",
        body,
        "limit: 10\nl:\n  - {n: a, v: 1}\n  - {n: b, v: 11}\n",
    );
    let i = issues(&d);
    assert_eq!(i.len(), 1, "{i:?}");
    assert!(i[0].starts_with(".l[n=b].v:"), "{i:?}");
}

// A node that exists only through a default is in the accessible tree (§6.4.1), so its
// `must` is checked (§7.5.3); a false `when` makes it not exist instead of an error.

const IMPLICIT: &str = "leaf z { type string; }
  leaf x { type uint8; default 3; must '. > 5' { error-message \"x too small\"; } }
  container np { must 'count(../z) = 1' { error-message \"z is needed\"; } }
  container pr { presence \"p\"; must 'false()' { error-message \"pr never\"; } }";

#[test]
fn must_of_a_leaf_that_exists_through_its_default_is_checked() {
    let d = db("imp-default", IMPLICIT, "z: q\n");
    reported(&d, "x too small");
    let i = issues(&d);
    assert!(
        i.iter()
            .any(|m| m.starts_with(".x:") && m.contains("exists through a default")),
        "{i:?}"
    );
}

#[test]
fn a_value_that_satisfies_the_must_replaces_the_default() {
    ok(&db("imp-value", IMPLICIT, "z: q\nx: 9\n"));
}

#[test]
fn must_of_an_absent_non_presence_container_is_checked() {
    // np exists without data (§6.4.1) and its must needs a z
    let d = db("imp-np", "leaf z { type string; }\ncontainer np { must 'count(../z) = 1' { error-message \"z is needed\"; } }\nleaf y { type string; }", "y: q\n");
    reported(&d, "z is needed");
    ok(&db(
        "imp-np-ok",
        "leaf z { type string; }\ncontainer np { must 'count(../z) = 1' { error-message \"z is needed\"; } }\nleaf y { type string; }",
        "y: q\nz: v\n",
    ));
}

#[test]
fn must_of_an_absent_presence_container_is_not_checked() {
    let d = db(
        "imp-pr",
        "leaf z { type string; }\ncontainer pr { presence \"p\"; must 'false()' { error-message \"pr never\"; } }",
        "z: q\n",
    );
    ok(&d);
    // present, it is checked
    reported(
        &db(
            "imp-pr2",
            "leaf z { type string; }\ncontainer pr { presence \"p\"; must 'false()' { error-message \"pr never\"; } }",
            "z: q\npr: {}\n",
        ),
        "pr never",
    );
}

#[test]
fn a_false_when_removes_an_implicit_node_and_what_is_below_it() {
    let body = "leaf z { type string; }
        container c { when '../z = \"no\"';
          leaf d { type uint8; default 1; must '. > 5' { error-message \"d too small\"; } } }";
    // when is false: c does not exist, so neither it nor d is an error or checked
    ok(&db("imp-when", body, "z: yes\n"));
    // when is true: c exists implicitly and d's must fails
    reported(&db("imp-when2", body, "z: no\n"), "d too small");
}

#[test]
fn must_with_deref_and_derived_from() {
    let body = "identity base; identity red { base base; }
        list item { key n; leaf n { type string; } leaf on { type boolean; } }
        leaf ref { type leafref { path '/item/n'; }
                   must 'deref(.)/../on = \"true\"' { error-message \"item is off\"; } }";
    ok(&db(
        "must-deref",
        body,
        "item:\n  - {n: a, on: true}\nref: a\n",
    ));
    reported(
        &db(
            "must-deref2",
            body,
            "item:\n  - {n: a, on: false}\nref: a\n",
        ),
        "item is off",
    );
}

#[test]
fn a_must_that_cannot_be_evaluated_is_reported() {
    let d = db(
        "must-err",
        "leaf x { type string; must 'nosuch()'; }",
        "x: a\n",
    );
    reported(&d, "cannot be evaluated");
}

#[test]
fn a_must_of_an_absent_node_is_not_checked() {
    ok(&db(
        "must-absent",
        "container c { presence p; must 'false()'; }",
        "{}\n",
    ));
}

#[test]
fn must_added_by_refine_is_checked() {
    let body = "grouping g { leaf x { type uint8; } }
                container c { uses g { refine x { must '. > 1'; } } }";
    reported(
        &db("must-refine", body, "c: {x: 0}\n"),
        "`must . > 1` is false",
    );
    ok(&db("must-refine2", body, "c: {x: 5}\n"));
}

// --- when ---------------------------------------------------------------------

const WHEN: &str = "container c { leaf kind { type string; }
  leaf extra { type string; when \"../kind = 'x'\"; } }";

#[test]
fn data_under_a_true_when_is_valid() {
    ok(&db("when-ok", WHEN, "c: {kind: x, extra: e}\n"));
}

#[test]
fn data_under_a_false_when_is_reported() {
    let d = db("when-bad", WHEN, "c: {kind: y, extra: e}\n");
    reported(&d, "`when ../kind = 'x'` is false");
    assert!(issues(&d)[0].starts_with(".c.extra:"), "{:?}", issues(&d));
}

#[test]
fn an_absent_node_with_a_false_when_is_fine() {
    ok(&db("when-absent", WHEN, "c: {kind: y}\n"));
}

#[test]
fn the_context_of_a_when_is_a_dummy_node_without_value() {
    // §7.21.5: `.` is the node replaced by a dummy, so its value is empty.
    let body = "leaf a { type string; when \". = ''\"; } leaf b { type string; when \". = 'v'\"; }";
    ok(&db("when-dummy", body, "a: v\n"));
    reported(
        &db("when-dummy2", body, "b: v\n"),
        "`when . = 'v'` is false",
    );
}

#[test]
fn when_of_an_augment_has_the_target_as_context() {
    let body = "container c { leaf kind { type string; } }
                augment '/c' { when \"kind = 'x'\"; leaf aug { type string; } }";
    ok(&db("aug-ok", body, "c: {kind: x, aug: v}\n"));
    reported(
        &db("aug-bad", body, "c: {kind: y, aug: v}\n"),
        "`when kind = 'x'` is false",
    );
}

#[test]
fn when_of_uses_and_of_choice_have_the_parent_as_context() {
    let body = "grouping g { leaf gl { type string; } }
        container c { leaf kind { type string; }
          uses g { when \"kind = 'x'\"; }
          choice ch { when \"kind = 'x'\"; leaf cl { type string; } } }";
    ok(&db("uses-ok", body, "c: {kind: x, gl: v, cl: w}\n"));
    let d = db("uses-bad", body, "c: {kind: y, gl: v, cl: w}\n");
    let i = issues(&d);
    assert_eq!(i.len(), 2, "{i:?}");
    assert!(i.iter().any(|m| m.starts_with(".c.gl:")) && i.iter().any(|m| m.starts_with(".c.cl:")));
}

#[test]
fn when_of_a_case_has_the_parent_as_context() {
    let body = "container c { leaf kind { type string; }
          choice ch { case one { when \"kind = 'x'\"; leaf o { type string; } } case two { leaf t { type string; } } } }";
    ok(&db("case-ok", body, "c: {kind: x, o: v}\n"));
    reported(
        &db("case-bad", body, "c: {kind: y, o: v}\n"),
        "`when kind = 'x'` is false",
    );
    ok(&db("case-other", body, "c: {kind: y, t: v}\n"));
}

#[test]
fn a_when_that_cannot_be_evaluated_is_reported() {
    let d = db(
        "when-err",
        "leaf x { type string; when 'nosuch()'; }",
        "x: a\n",
    );
    reported(&d, "cannot be evaluated");
}

#[test]
fn when_sees_default_values() {
    let body = "container c { leaf mode { type string; default fast; }
                              leaf extra { type string; when \"../mode = 'fast'\"; } }";
    ok(&db("when-default", body, "c: {extra: e}\n"));
    reported(
        &db("when-default2", body, "c: {mode: slow, extra: e}\n"),
        "is false",
    );
}

// --- §8.1: mandatory, min-elements and choice are exempt under a false when ----

const MAND: &str = "container c { leaf kind { type string; }
  leaf extra { type string; mandatory true; when \"../kind = 'x'\"; } }";

#[test]
fn a_mandatory_leaf_is_required_while_its_when_is_true() {
    reported(
        &db("mand-req", MAND, "c: {kind: x}\n"),
        "mandatory leaf is missing",
    );
    ok(&db("mand-req2", MAND, "c: {kind: x, extra: e}\n"));
}

#[test]
fn a_mandatory_leaf_is_not_required_while_its_when_is_false() {
    ok(&db("mand-exempt", MAND, "c: {kind: y}\n"));
}

#[test]
fn a_conditionally_mandatory_augment_follows_the_condition() {
    let body = "container c { leaf kind { type string; } }
        augment '/c' { when \"kind = 'x'\"; leaf extra { type string; mandatory true; } }";
    ok(&db("aug-mand", body, "c: {kind: y}\n"));
    reported(
        &db("aug-mand2", body, "c: {kind: x}\n"),
        "mandatory leaf is missing",
    );
}

#[test]
fn an_ancestor_with_a_false_when_exempts_what_is_below() {
    let body = "container c { leaf kind { type string; }
        container inner { when \"../kind = 'x'\"; leaf need { type string; mandatory true; } } }";
    ok(&db("anc-exempt", body, "c: {kind: y}\n"));
    reported(
        &db("anc-req", body, "c: {kind: x}\n"),
        "mandatory leaf is missing",
    );
}

#[test]
fn min_elements_follows_the_when_too() {
    let body = "container c { leaf kind { type string; }
        list l { key n; min-elements 1; when \"../kind = 'x'\"; leaf n { type string; } } }";
    ok(&db("min-exempt", body, "c: {kind: y}\n"));
    reported(&db("min-req", body, "c: {kind: x}\n"), "min-elements is 1");
}

#[test]
fn a_mandatory_choice_follows_the_when_too() {
    let body = "container c { leaf kind { type string; }
        choice ch { mandatory true; when \"kind = 'x'\";
          leaf a { type string; } leaf b { type string; } } }";
    ok(&db("choice-exempt", body, "c: {kind: y}\n"));
    reported(
        &db("choice-req", body, "c: {kind: x}\n"),
        "mandatory choice",
    );
}

#[test]
fn a_case_when_exempts_its_mandatory_leaf() {
    let body = "container c { leaf kind { type string; }
        choice ch { default one;
          case one { when \"kind = 'x'\"; leaf need { type string; mandatory true; } }
          case two { leaf t { type string; } } } }";
    ok(&db("case-exempt", body, "c: {kind: y, t: v}\n"));
}

#[test]
fn a_mandatory_leaf_without_any_when_is_still_required() {
    let body =
        "container c { leaf need { type string; mandatory true; } leaf other { type string; } }";
    reported(
        &db("plain-mand", body, "c: {other: o}\n"),
        "mandatory leaf is missing",
    );
}
