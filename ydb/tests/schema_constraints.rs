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

// --- order and cycles of `when` (§7.21.5) ------------------------------------------

const CHAIN: &str = "leaf k { type string; }
  leaf a { type uint8; when '../k = \"x\"'; }
  leaf b { type uint8; when '../a = 1'; }";

#[test]
fn a_when_that_reaches_another_when_is_evaluated_after_it() {
    // k = x: a's when is true, so a exists and b's when (a = 1) is true
    ok(&db("when-chain-ok", CHAIN, "k: x\na: 1\nb: 2\n"));
}

#[test]
fn a_node_under_a_false_when_does_not_exist_for_another_when() {
    // k = y: a's when is false, a is reported; a does not exist for b's when, so
    // `../a = 1` is false for b as well, though a holds the value 1
    let d = db("when-chain-bad", CHAIN, "k: y\na: 1\nb: 2\n");
    let i = issues(&d);
    assert!(
        i.iter()
            .any(|m| m.starts_with(".a:") && m.contains("is false")),
        "{i:?}"
    );
    assert!(
        i.iter()
            .any(|m| m.starts_with(".b:") && m.contains("is false")),
        "{i:?}"
    );
}

#[test]
fn a_node_under_a_false_when_is_also_hidden_from_must() {
    let body = "leaf k { type string; }
        container c { when '../k = \"x\"'; leaf v { type uint8; } }
        leaf w { type uint8; must 'count(../c/v) = 1' { error-message \"v needed\"; } }";
    ok(&db("when-must-ok", body, "k: x\nc: {v: 1}\nw: 2\n"));
    reported(
        &db("when-must-bad", body, "k: y\nc: {v: 1}\nw: 2\n"),
        "v needed",
    );
}

const CYCLE: &str = "leaf a { type uint8; when '../b'; }
  leaf b { type uint8; when '../a'; }";

#[test]
fn circular_when_expressions_are_reported() {
    let d = db("when-cycle", CYCLE, "a: 1\nb: 2\n");
    let i = issues(&d);
    assert!(
        i.iter()
            .any(|m| m.contains("depend on each other circularly")
                && m.contains(".a")
                && m.contains(".b")),
        "{i:?}"
    );
}

#[test]
fn nodes_in_a_cycle_are_not_hidden_and_no_cycle_means_no_report() {
    // reporting the cycle does not make a or b a second error
    let i = issues(&db("when-cycle2", CYCLE, "a: 1\nb: 2\n"));
    assert!(i.iter().all(|m| m.contains("circularly")), "{i:?}");
    // a one-way dependency is not a cycle
    let i = issues(&db(
        "when-nocycle",
        "leaf a { type uint8; }\nleaf b { type uint8; when '../a'; }",
        "a: 1\nb: 2\n",
    ));
    assert!(i.is_empty(), "{i:?}");
}

#[test]
fn instances_of_the_same_node_are_not_a_cycle() {
    // every entry's `when` looks at the other entries (§7.21.5 replaces them by the dummy)
    let body = "list l { key n; leaf n { type string; } leaf v { type uint8; when 'count(../../l) < 5'; } }";
    ok(&db(
        "when-same",
        body,
        "l:\n  - {n: a, v: 1}\n  - {n: b, v: 2}\n  - {n: c, v: 3}\n",
    ));
}

// --- the nodes a statement adds are removed while its `when` is evaluated (§7.21.5) --

const AUG: &str = "container c { leaf k { type string; } }
  augment \"/c\" { when \"WHEN\"; leaf extra { type uint8; } }";
const USES: &str = "grouping g { leaf u { type uint8; } }
  container d { leaf k { type string; } uses g { when \"WHEN\"; } }";
const CASE: &str = "container e { leaf k { type string; }
  choice ch { case one { when \"WHEN\"; leaf o { type uint8; } } } }";

fn with(body: &str, when: &str) -> String {
    body.replace("WHEN", when)
}

#[test]
fn an_augment_when_does_not_see_the_nodes_the_augment_adds() {
    // `extra` is added by the augment: the when cannot see it, so count is 0
    ok(&db(
        "rm-aug",
        &with(AUG, "count(extra) = 0"),
        "c: {k: a, extra: 1}\n",
    ));
    // `k` is not added by it: the when sees it
    ok(&db(
        "rm-aug2",
        &with(AUG, "k = 'x'"),
        "c: {k: x, extra: 1}\n",
    ));
    reported(
        &db("rm-aug3", &with(AUG, "k = 'x'"), "c: {k: y, extra: 1}\n"),
        "`when k = 'x'` is false",
    );
}

#[test]
fn a_uses_when_does_not_see_the_nodes_the_grouping_adds() {
    ok(&db(
        "rm-uses",
        &with(USES, "count(u) = 0"),
        "d: {k: a, u: 1}\n",
    ));
    reported(
        &db("rm-uses2", &with(USES, "k = 'x'"), "d: {k: y, u: 1}\n"),
        "`when k = 'x'` is false",
    );
}

#[test]
fn a_case_when_does_not_see_the_nodes_of_the_case() {
    ok(&db(
        "rm-case",
        &with(CASE, "count(o) = 0"),
        "e: {k: a, o: 1}\n",
    ));
    reported(
        &db("rm-case2", &with(CASE, "k = 'x'"), "e: {k: y, o: 1}\n"),
        "`when k = 'x'` is false",
    );
}

#[test]
fn a_must_still_sees_the_nodes_an_augment_adds() {
    // only the `when` of the statement removes them, not other expressions
    let body = format!(
        "{}\ncontainer m {{ leaf w {{ type uint8; }} must 'count(../c/extra) = 1'; }}",
        with(AUG, "count(extra) = 0")
    );
    ok(&db("rm-must", &body, "c: {k: a, extra: 1}\nm: {w: 1}\n"));
    reported(
        &db("rm-must2", &body, "c: {k: a}\nm: {w: 1}\n"),
        "count(../c/extra) = 1",
    );
}

// --- the helpers a modification uses (§8.2) -------------------------------------------

#[test]
fn nodes_with_false_when_lists_the_nodes_and_not_what_is_below_them() {
    let body = "leaf k { type string; }
        container c { when '../k = \"x\"'; leaf d { type uint8; } }
        leaf e { type uint8; when '../k = \"y\"'; }";
    let d = db("fw", body, "k: y\nc: {d: 1}\ne: 2\n");
    let set = d.schema().unwrap();
    let bad: Vec<String> = set
        .nodes_with_false_when(d.root())
        .iter()
        .map(|p| p.to_string())
        .collect();
    assert_eq!(bad, [".c"], "c is false, d goes with it, e holds");
    let d = db("fw2", body, "k: x\nc: {d: 1}\n");
    assert!(d
        .schema()
        .unwrap()
        .nodes_with_false_when(d.root())
        .is_empty());
}

#[test]
fn case_conflicts_lists_the_data_of_each_case_present() {
    let body = "container c { choice ch { case one { leaf a { type string; } }
                                         case two { leaf b { type string; } leaf f { type string; } } } }";
    let d = db("cc", body, "c: {a: 1, b: 2, f: 3}\n");
    let groups = d.schema().unwrap().case_conflicts(d.root());
    assert_eq!(groups.len(), 1);
    let names: Vec<Vec<String>> = groups[0]
        .iter()
        .map(|g| g.iter().map(|p| p.to_string()).collect())
        .collect();
    assert_eq!(names, [vec![".c.a"], vec![".c.b", ".c.f"]]);
    let d = db("cc2", body, "c: {a: 1}\n");
    assert!(d.schema().unwrap().case_conflicts(d.root()).is_empty());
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
