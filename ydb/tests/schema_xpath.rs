//! XPath over YANG data (RFC 7950 §6.4.1) and the functions of §10. Every
//! function and rule has a case that selects or holds and one that does not.

use std::path::PathBuf;

use ydb::{Path, SchemaSet, WarningKind, XValue, Ydb};

fn write(test: &str, name: &str, text: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("ydb-xpath-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join(format!("{name}.yang"));
    std::fs::write(&f, text).unwrap();
    f
}

const U: &str = "module u { yang-version 1.1; namespace \"urn:u\"; prefix u;
  identity color;
  identity red { base color; }
  leaf ext { type string; } }";

const T: &str = "module t { yang-version 1.1; namespace \"urn:t\"; prefix t;
  import u { prefix uu; }
  identity base;
  identity eth { base base; }
  identity fast { base eth; }
  identity other { base base; }
  container c {
    leaf kind { type string; }
    leaf n { type uint8; default 5; }
    leaf id { type identityref { base base; } }
    leaf col { type identityref { base uu:color; } }
    leaf sev { type enumeration { enum low; enum mid { value 10; } enum high; } }
    leaf flags { type bits { bit UP; bit DOWN; } }
    leaf ref { type leafref { path \"/l/name\"; } }
    leaf inst { type instance-identifier; }
    leaf-list tag { type string; }
    leaf-list dflt { type string; default a; default b; }
    container np { leaf d { type string; default \"dd\"; } }
    container pr { presence \"p\"; leaf z { type string; } }
    choice ch { default one; case one { leaf o { type string; default \"1\"; } } case two { leaf w { type string; } } }
  }
  list l { key name; leaf name { type string; } leaf on { type boolean; } leaf v { type uint8; } }
  list two { key \"a b\"; leaf a { type string; } leaf b { type string; } }
  leaf top { type string; }
}";

fn db(test: &str, yaml: &str) -> Ydb {
    let mut s = SchemaSet::new();
    s.load_file(write(test, "u", U)).unwrap();
    s.load_file(write(test, "t", T)).unwrap();
    let mut db = Ydb::new(test);
    db.set_schema(s);
    db.write(yaml).unwrap();
    db
}

fn eval_at(db: &Ydb, at: &str, expr: &str) -> Result<XValue, ydb::Error> {
    let at = if at.is_empty() {
        Path::root()
    } else {
        Path::parse(at).unwrap()
    };
    db.schema().unwrap().xpath(db.root(), &at, "t", expr)
}

fn eval(db: &Ydb, expr: &str) -> XValue {
    eval_at(db, "", expr).unwrap_or_else(|e| panic!("`{expr}`: {e}"))
}

fn nodes(db: &Ydb, expr: &str) -> Vec<String> {
    match eval(db, expr) {
        XValue::Nodes(p) => p.iter().map(ToString::to_string).collect(),
        other => panic!("`{expr}` is not a node-set: {other:?}"),
    }
}

fn truth(db: &Ydb, expr: &str) -> bool {
    match eval(db, expr) {
        XValue::Bool(b) => b,
        other => panic!("`{expr}` is not a boolean: {other:?}"),
    }
}

fn number(db: &Ydb, expr: &str) -> f64 {
    match eval(db, expr) {
        XValue::Number(n) => n,
        other => panic!("`{expr}` is not a number: {other:?}"),
    }
}

fn text(db: &Ydb, expr: &str) -> String {
    match eval(db, expr) {
        XValue::String(s) => s,
        other => panic!("`{expr}` is not a string: {other:?}"),
    }
}

const DATA: &str = "c:
  kind: x
  id: fast
  col: u:red
  sev: mid
  flags: UP
  ref: b
  tag: [t1, t2]
l:
  - {name: a, on: true, v: 1}
  - {name: b, on: false, v: 2}
two:
  - {a: x, b: y}
top: hello
";

// --- the tree -------------------------------------------------------------------

#[test]
fn top_level_nodes_are_children_of_the_root() {
    let d = db("root", DATA);
    assert_eq!(nodes(&d, "/top"), [".top"]);
    assert_eq!(nodes(&d, "/c/kind"), [".c.kind"]);
    assert!(nodes(&d, "/nothing").is_empty());
    assert!(nodes(&d, "/c/nothing").is_empty());
}

#[test]
fn a_list_entry_is_an_element_named_after_the_list() {
    let d = db("entries", DATA);
    assert_eq!(nodes(&d, "/l").len(), 2);
    assert_eq!(nodes(&d, "/l[name='b']/v"), [".l[name=b].v"]);
    assert_eq!(text(&d, "string(/l[on = 'true']/name)"), "a");
    assert!(nodes(&d, "/l[name='zz']").is_empty());
}

#[test]
fn a_list_with_two_keys_is_found_by_both() {
    let d = db("twokeys", DATA);
    assert_eq!(nodes(&d, "/two[a='x'][b='y']").len(), 1);
    assert!(nodes(&d, "/two[a='x'][b='n']").is_empty());
}

#[test]
fn a_leaf_list_value_is_an_element() {
    let d = db("leaflist", DATA);
    assert_eq!(number(&d, "count(/c/tag)"), 2.0);
    assert!(truth(&d, "/c/tag = 't2'"));
    assert!(!truth(&d, "/c/tag = 't3'"));
}

#[test]
fn a_leaf_has_its_value_as_string_value() {
    let d = db("strval", DATA);
    assert_eq!(text(&d, "string(/c/kind)"), "x");
    assert_eq!(text(&d, "string(/c/nothing)"), "");
    assert_eq!(text(&d, "string(/top)"), "hello");
}

#[test]
fn numbers_compare_as_numbers() {
    let d = db("numbers", DATA);
    assert!(truth(&d, "/l[name='b']/v > /l[name='a']/v"));
    assert!(!truth(&d, "/l[name='a']/v > 1"));
    assert_eq!(number(&d, "sum(/l/v)"), 3.0);
}

#[test]
fn elements_come_in_schema_order_not_data_order() {
    let d = db("order", "top: t\nc:\n  kind: k\n  tag: [x]\n");
    // `c` is defined before `top` in the module.
    assert_eq!(nodes(&d, "/c | /top"), [".c", ".top"]);
}

#[test]
fn an_existing_leaf_default_is_in_use() {
    let d = db("dflt", "c:\n  kind: x\n");
    assert_eq!(text(&d, "string(/c/n)"), "5");
    assert!(truth(&d, "/c/n = 5"));
    assert_eq!(number(&d, "count(/c/dflt)"), 2.0, "leaf-list defaults");
}

#[test]
fn a_value_replaces_the_default() {
    let d = db("dflt2", "c:\n  n: 7\n  dflt: [z]\n");
    assert_eq!(text(&d, "string(/c/n)"), "7");
    assert_eq!(number(&d, "count(/c/dflt)"), 1.0);
}

#[test]
fn a_non_presence_container_exists_without_data_a_presence_one_does_not() {
    let d = db("np", "c:\n  kind: x\n");
    assert_eq!(number(&d, "count(/c/np)"), 1.0);
    assert_eq!(
        text(&d, "string(/c/np/d)"),
        "dd",
        "its leaf default exists too"
    );
    assert_eq!(number(&d, "count(/c/pr)"), 0.0);
    let d = db("pr", "c:\n  pr:\n    z: v\n");
    assert_eq!(number(&d, "count(/c/pr)"), 1.0);
}

#[test]
fn only_the_selected_case_of_a_choice_has_defaults() {
    let d = db("choice", "c:\n  kind: x\n");
    assert_eq!(text(&d, "string(/c/o)"), "1", "default case");
    let d = db("choice2", "c:\n  w: v\n");
    assert_eq!(number(&d, "count(/c/o)"), 0.0, "case two is chosen");
    assert_eq!(number(&d, "count(/c/w)"), 1.0);
}

#[test]
fn nodes_belong_to_the_namespace_of_their_module() {
    let d = db("ns", "c:\n  kind: x\n");
    assert_eq!(text(&d, "namespace-uri(/c)"), "t");
    assert_eq!(text(&d, "local-name(/c)"), "c");
}

#[test]
fn a_prefix_of_the_module_selects_by_module() {
    let d = db("prefix", "c:\n  kind: x\n");
    assert_eq!(nodes(&d, "/t:c/t:kind"), [".c.kind"]);
    assert!(nodes(&d, "/uu:c").is_empty(), "c is not in module u");
    assert!(eval_at(&d, "", "/nope:c").is_err(), "undeclared prefix");
}

#[test]
fn parent_and_ancestor_axes_reach_the_root() {
    let d = db("axes", DATA);
    assert_eq!(nodes(&d, "/l[name='a']/v/../name"), [".l[name=a].name"]);
    assert_eq!(number(&d, "count(/c/kind/ancestor::*)"), 1.0);
    assert!(nodes(&d, "/..").is_empty());
}

#[test]
fn the_context_node_is_the_one_at_the_path() {
    let d = db("ctx", DATA);
    let v = eval_at(&d, ".l[name=b]", "name").unwrap();
    assert_eq!(
        v,
        XValue::Nodes(vec![Path::parse(".l[name=b].name").unwrap()])
    );
    assert_eq!(
        eval_at(&d, ".l[name=b]", "string(v)").unwrap(),
        XValue::String("2".into())
    );
    assert!(eval_at(&d, ".l[name=zz]", "name").is_err(), "no such node");
}

#[test]
fn unknown_module_and_bad_expression_are_errors() {
    let d = db("errs", DATA);
    let s = d.schema().unwrap();
    assert!(s.xpath(d.root(), &Path::root(), "nomod", "/c").is_err());
    assert!(eval_at(&d, "", "/c[").is_err());
    assert!(eval_at(&d, "", "nosuch()").is_err());
}

// --- current() ------------------------------------------------------------------

#[test]
fn current_is_the_context_node_inside_a_predicate() {
    let d = db("current", DATA);
    // The list entry whose name is the leafref `ref` of the container.
    assert_eq!(
        nodes_at(&d, ".c.ref", "/l[name = current()]/v"),
        [".l[name=b].v"]
    );
}

#[test]
fn current_fails_with_arguments_and_finds_nothing_for_another_value() {
    let d = db("current2", DATA);
    assert!(eval_at(&d, ".c.ref", "current(1)").is_err());
    assert!(
        nodes_at(&d, ".c.kind", "/l[name = current()]").is_empty(),
        "kind is x"
    );
}

fn nodes_at(db: &Ydb, at: &str, expr: &str) -> Vec<String> {
    match eval_at(db, at, expr).unwrap() {
        XValue::Nodes(p) => p.iter().map(ToString::to_string).collect(),
        other => panic!("not a node-set: {other:?}"),
    }
}

// --- re-match() -------------------------------------------------------------------

#[test]
fn re_match_matches_the_whole_string() {
    let d = db("rematch", DATA);
    assert!(truth(
        &d,
        "re-match('1.22.333', '\\d{1,3}\\.\\d{1,3}\\.\\d{1,3}')"
    ));
    assert!(truth(&d, "re-match(/top, 'hel+o')"));
    assert!(!truth(&d, "re-match(/top, 'hel')"), "implicitly anchored");
    assert!(!truth(&d, "re-match('abc', 'x')"));
}

#[test]
fn re_match_selects_list_entries_and_rejects_a_bad_pattern() {
    let d = db("rematch2", DATA);
    assert_eq!(number(&d, "count(/l[re-match(name, '[ab]')])"), 2.0);
    assert_eq!(number(&d, "count(/l[re-match(name, 'a')])"), 1.0);
    assert!(eval_at(&d, "", "re-match('a', '(')").is_err());
    assert!(eval_at(&d, "", "re-match('a')").is_err());
}

// --- deref() ----------------------------------------------------------------------

#[test]
fn deref_follows_a_leafref() {
    let d = db("deref", DATA);
    assert_eq!(nodes(&d, "deref(/c/ref)"), [".l[name=b].name"]);
    assert_eq!(nodes(&d, "deref(/c/ref)/../v"), [".l[name=b].v"]);
    assert!(truth(&d, "deref(/c/ref)/../on = 'false'"));
}

#[test]
fn deref_gives_nothing_for_a_dangling_or_other_node() {
    let d = db("deref2", "c:\n  ref: zz\n  kind: x\nl:\n  - {name: a}\n");
    assert!(
        nodes(&d, "deref(/c/ref)").is_empty(),
        "no target has the value"
    );
    assert!(
        nodes(&d, "deref(/c/kind)").is_empty(),
        "a string is not a reference"
    );
    assert!(nodes(&d, "deref(/c/nothing)").is_empty(), "empty set");
    assert!(eval_at(&d, "", "deref('x')").is_err(), "not a node-set");
}

#[test]
fn deref_follows_an_instance_identifier() {
    let d = db(
        "deref3",
        "c:\n  inst: /t:l[t:name='a']/t:v\nl:\n  - {name: a, v: 9}\n",
    );
    assert_eq!(nodes(&d, "deref(/c/inst)"), [".l[name=a].v"]);
    let d = db(
        "deref4",
        "c:\n  inst: /t:l[t:name='q']/t:v\nl:\n  - {name: a, v: 9}\n",
    );
    assert!(nodes(&d, "deref(/c/inst)").is_empty());
}

// --- derived-from(), derived-from-or-self() ------------------------------------------

#[test]
fn derived_from_is_true_for_a_derived_identity_and_false_for_the_identity_itself() {
    let d = db("derived", DATA);
    assert!(
        truth(&d, "derived-from(/c/id, 'eth')"),
        "fast is derived from eth"
    );
    assert!(truth(&d, "derived-from(/c/id, 'base')"), "indirectly");
    assert!(!truth(&d, "derived-from(/c/id, 'fast')"), "not from itself");
    assert!(!truth(&d, "derived-from(/c/id, 'other')"), "a sibling");
}

#[test]
fn derived_from_or_self_includes_the_identity_itself() {
    let d = db("derived2", DATA);
    assert!(truth(&d, "derived-from-or-self(/c/id, 'fast')"));
    assert!(truth(&d, "derived-from-or-self(/c/id, 'eth')"));
    assert!(!truth(&d, "derived-from-or-self(/c/id, 'other')"));
}

#[test]
fn derived_from_uses_the_prefixes_of_the_module() {
    let d = db("derived3", DATA);
    assert!(truth(&d, "derived-from(/c/col, 'uu:color')"));
    assert!(truth(&d, "derived-from-or-self(/c/col, 'uu:red')"));
    assert!(!truth(&d, "derived-from(/c/col, 'uu:red')"));
    assert!(truth(&d, "derived-from(/c/id, 't:base')"), "own prefix");
    assert!(
        eval_at(&d, "", "derived-from(/c/id, 'zz:base')").is_err(),
        "undeclared prefix"
    );
    assert!(
        eval_at(&d, "", "derived-from(/c/id, 'unknown')").is_err(),
        "no such identity"
    );
}

#[test]
fn derived_from_is_false_for_a_node_that_is_not_an_identityref_or_is_missing() {
    let d = db("derived4", DATA);
    assert!(!truth(&d, "derived-from(/c/kind, 'base')"));
    assert!(!truth(&d, "derived-from(/c/nothing, 'base')"));
    assert!(eval_at(&d, "", "derived-from(/c/id)").is_err());
    assert!(eval_at(&d, "", "derived-from('x', 'base')").is_err());
}

#[test]
fn an_identityref_has_the_qualified_name_as_string_value() {
    let d = db("identstr", DATA);
    // §9.10.3: prefix of the module that imported the identity's module.
    assert_eq!(text(&d, "string(/c/col)"), "uu:red");
    assert_eq!(text(&d, "string(/c/id)"), "t:fast");
    assert!(truth(&d, "/c/col = 'uu:red'"));
    assert!(!truth(&d, "/c/col = 'red'"));
}

// --- enum-value() -----------------------------------------------------------------

#[test]
fn enum_value_gives_the_value_of_the_enum() {
    let d = db("enumv", DATA);
    assert_eq!(number(&d, "enum-value(/c/sev)"), 10.0);
    assert!(truth(&d, "enum-value(/c/sev) >= 5"));
    let d = db("enumv2", "c:\n  sev: high\n");
    assert_eq!(
        number(&d, "enum-value(/c/sev)"),
        11.0,
        "one more than the largest so far"
    );
    let d = db("enumv3", "c:\n  sev: low\n");
    assert_eq!(number(&d, "enum-value(/c/sev)"), 0.0, "the first is 0");
}

#[test]
fn enum_value_is_nan_for_other_types_and_empty_sets() {
    let d = db("enumv4", DATA);
    assert!(number(&d, "enum-value(/c/kind)").is_nan());
    assert!(number(&d, "enum-value(/c/nothing)").is_nan());
    assert!(!truth(&d, "enum-value(/c/kind) >= 0"));
    assert!(eval_at(&d, "", "enum-value()").is_err());
}

// --- bit-is-set() -----------------------------------------------------------------

#[test]
fn bit_is_set_tests_one_bit() {
    let d = db("bits", "c:\n  flags: UP DOWN\n");
    assert!(truth(&d, "bit-is-set(/c/flags, 'UP')"));
    assert!(truth(&d, "bit-is-set(/c/flags, 'DOWN')"));
    let d = db("bits2", DATA);
    assert!(truth(&d, "bit-is-set(/c/flags, 'UP')"));
    assert!(!truth(&d, "bit-is-set(/c/flags, 'DOWN')"));
}

#[test]
fn bit_is_set_is_false_for_other_types_and_empty_sets() {
    let d = db("bits3", DATA);
    assert!(!truth(&d, "bit-is-set(/c/kind, 'UP')"));
    assert!(!truth(&d, "bit-is-set(/c/nothing, 'UP')"));
    assert!(!truth(&d, "bit-is-set(/c/flags, 'NOPE')"));
    assert!(eval_at(&d, "", "bit-is-set(/c/flags)").is_err());
}

// --- when / must are parsed at load ------------------------------------------------

fn load_t(test: &str, body: &str) -> Result<SchemaSet, ydb::Error> {
    let m = format!("module m {{ yang-version 1.1; namespace \"urn:m\"; prefix m;\n{body}\n}}");
    let mut s = SchemaSet::new();
    s.load_file(write(test, "m", &m)).map(|_| s)
}

#[test]
fn a_valid_when_and_must_are_kept_with_their_module() {
    let s = load_t(
        "kept",
        "leaf a { type string; }\n leaf b { type string; when \"../a = 'x'\"; must \"string-length(.) > 1\" { error-message \"too short\"; } }",
    )
    .unwrap();
    let b = s.roots().iter().find(|n| n.name == "b").unwrap();
    assert_eq!(b.whens.len(), 1);
    assert_eq!(b.whens[0].source, "../a = 'x'");
    assert_eq!(b.whens[0].module, "m");
    assert!(!b.whens[0].on_parent);
    assert_eq!(b.musts.len(), 1);
    assert_eq!(b.musts[0].message.as_deref(), Some("too short"));
    let a = s.roots().iter().find(|n| n.name == "a").unwrap();
    assert!(a.whens.is_empty() && a.musts.is_empty());
}

#[test]
fn an_expression_that_does_not_parse_is_reported() {
    let e = load_t("badwhen", "leaf a { type string; when \"../b[\"; }").unwrap_err();
    assert!(e.to_string().contains("when"), "{e}");
    let e = load_t("badmust", "leaf a { type string; must \"1 +\"; }").unwrap_err();
    assert!(e.to_string().contains("must"), "{e}");
}

#[test]
fn a_lenient_load_drops_the_bad_expression_and_warns() {
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    let m = "module m { yang-version 1.1; namespace \"urn:m\"; prefix m; leaf a { type string; must \"1 +\"; must \"true()\"; } }";
    s.load_file(write("lenient", "m", m)).unwrap();
    assert!(s
        .warnings()
        .iter()
        .any(|w| w.kind == WarningKind::InvalidXPath));
    let a = s.roots().iter().find(|n| n.name == "a").unwrap();
    assert_eq!(a.musts.len(), 1, "only the valid one is kept");
}

#[test]
fn when_of_an_augment_uses_and_choice_has_the_parent_as_context() {
    let s = load_t(
        "parentctx",
        "container c { leaf k { type string; } }
         grouping g { leaf gl { type string; } }
         augment \"/c\" { when \"k = 'x'\"; leaf aug { type string; } }
         container d { uses g { when \"true()\"; } choice ch { when \"true()\"; leaf cl { type string; } } }",
    )
    .unwrap();
    let c = s.roots().iter().find(|n| n.name == "c").unwrap();
    let aug = c.children.iter().find(|n| n.name == "aug").unwrap();
    assert!(aug.whens[0].on_parent, "augment");
    let d = s.roots().iter().find(|n| n.name == "d").unwrap();
    let gl = d.children.iter().find(|n| n.name == "gl").unwrap();
    assert!(gl.whens[0].on_parent, "uses");
    let ch = d.children.iter().find(|n| n.name == "ch").unwrap();
    assert!(ch.whens[0].on_parent, "choice");
}

#[test]
fn a_refine_adds_a_must() {
    let s = load_t(
        "refinemust",
        "grouping g { leaf x { type string; } }
         container c { uses g { refine x { must \"true()\"; } } }",
    )
    .unwrap();
    let c = s.roots().iter().find(|n| n.name == "c").unwrap();
    assert_eq!(c.children[0].musts.len(), 1);
}

#[test]
fn enum_values_follow_section_9_6_4_2() {
    let s = load_t(
        "enumvals",
        "leaf e { type enumeration { enum a; enum b { value 5; } enum c; enum d { value -1; } enum e; } }",
    )
    .unwrap();
    let e = s.roots().iter().find(|n| n.name == "e").unwrap();
    let ydb::SKind::Leaf { ty, .. } = &e.kind else {
        panic!()
    };
    assert_eq!(ty.enum_values, [0, 5, 6, -1, 7]);
}
