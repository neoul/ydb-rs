//! One test per function, operator, axis and rule, on a toy tree. Every item has
//! a case that works and a case that must fail or select nothing.

use std::rc::Rc;

use super::*;

// --- a toy tree, written as mini XML: `<a><b>1</b><x:c/></a>` ----------------

struct TN {
    ns: String,
    name: String,
    text: String,
    parent: Option<usize>,
    children: Vec<usize>,
}

struct Tree {
    nodes: Vec<TN>,
}

#[derive(Clone)]
struct T {
    tree: Rc<Tree>,
    id: usize,
}

impl std::fmt::Debug for T {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "T#{}", self.id)
    }
}

impl PartialEq for T {
    fn eq(&self, o: &T) -> bool {
        self.id == o.id
    }
}

impl XNode for T {
    fn parent(&self) -> Option<T> {
        self.tree.nodes[self.id].parent.map(|id| T {
            tree: self.tree.clone(),
            id,
        })
    }
    fn children(&self) -> Vec<T> {
        self.tree.nodes[self.id]
            .children
            .iter()
            .map(|&id| T {
                tree: self.tree.clone(),
                id,
            })
            .collect()
    }
    fn name(&self) -> Option<(String, String)> {
        let n = &self.tree.nodes[self.id];
        if self.id == 0 {
            None
        } else {
            Some((n.ns.clone(), n.name.clone()))
        }
    }
    fn string_value(&self) -> String {
        let n = &self.tree.nodes[self.id];
        let mut s = n.text.clone();
        for c in self.children() {
            s.push_str(&c.string_value());
        }
        s
    }
}

fn build(xml: &str) -> T {
    let mut nodes = vec![TN {
        ns: String::new(),
        name: String::new(),
        text: String::new(),
        parent: None,
        children: vec![],
    }];
    let mut stack = vec![0usize];
    let c: Vec<char> = xml.chars().collect();
    let mut i = 0;
    while i < c.len() {
        if c[i] == '<' {
            let end = c[i..].iter().position(|&x| x == '>').unwrap() + i;
            let tag: String = c[i + 1..end].iter().collect();
            i = end + 1;
            if let Some(_close) = tag.strip_prefix('/') {
                stack.pop();
                continue;
            }
            let selfclose = tag.ends_with('/');
            let tag = tag.trim_end_matches('/');
            let (ns, name) = tag.split_once(':').unwrap_or(("", tag));
            let id = nodes.len();
            let parent = *stack.last().unwrap();
            nodes.push(TN {
                ns: ns.into(),
                name: name.into(),
                text: String::new(),
                parent: Some(parent),
                children: vec![],
            });
            nodes[parent].children.push(id);
            if !selfclose {
                stack.push(id);
            }
        } else {
            let start = i;
            while i < c.len() && c[i] != '<' {
                i += 1;
            }
            let t: String = c[start..i].iter().collect();
            nodes[*stack.last().unwrap()].text.push_str(&t);
        }
    }
    T {
        tree: Rc::new(Tree { nodes }),
        id: 0,
    }
}

fn prefixes(p: &str) -> Option<String> {
    if p == "bad" {
        None
    } else {
        Some(p.to_owned())
    }
}

/// Evaluate `expr` with `at` (a path of child indexes from the root) as context.
fn run_at(xml: &str, at: &[usize], expr: &str) -> Result<Value<T>, XPathError> {
    let mut node = build(xml);
    for &i in at {
        node = node.children()[i].clone();
    }
    let ctx = Context::new(node, &prefixes);
    Xpath::parse(expr)?.evaluate(&ctx)
}

fn run(xml: &str, expr: &str) -> Result<Value<T>, XPathError> {
    run_at(xml, &[], expr)
}

/// String-values of the selected nodes.
fn nodes(xml: &str, expr: &str) -> Vec<String> {
    match run(xml, expr).unwrap() {
        Value::NodeSet(n) => n.iter().map(XNode::string_value).collect(),
        other => panic!("not a node-set: {other:?}"),
    }
}

fn nodes_at(xml: &str, at: &[usize], expr: &str) -> Vec<String> {
    match run_at(xml, at, expr).unwrap() {
        Value::NodeSet(n) => n.iter().map(XNode::string_value).collect(),
        other => panic!("not a node-set: {other:?}"),
    }
}

fn s(xml: &str, expr: &str) -> String {
    run(xml, expr).unwrap().to_str()
}

fn num(expr: &str) -> f64 {
    run("<a/>", expr).unwrap().to_num()
}

fn b(xml: &str, expr: &str) -> bool {
    run(xml, expr).unwrap().to_bool()
}

fn fails(xml: &str, expr: &str) -> String {
    match run(xml, expr) {
        Err(e) => e.0,
        Ok(v) => panic!("`{expr}` should fail, gave {v:?}"),
    }
}

const DOC: &str =
    "<doc><ch><t>one</t><p>1</p><p>2</p></ch><ch><t>two</t><p>3</p></ch><ap>x</ap></doc>";

// --- parsing -----------------------------------------------------------------

#[test]
fn parse_accepts_valid_expressions() {
    for e in [
        "a",
        "/",
        "/a/b",
        "//a",
        "a//b",
        ".",
        "..",
        "@x",
        "*",
        "a[1]",
        "a | b",
        "-1",
        "1 + 2 * 3",
        "a and b or c",
        "f(1, 'x')",
        "(a)[1]/b",
        "child::a",
        "descendant-or-self::node()",
        "a:b",
        "a:*",
        "text()",
        "processing-instruction('x')",
        "$v",
        "a div 2 mod 3",
        "1 < 2",
    ] {
        assert!(Xpath::parse(e).is_ok(), "{e}");
    }
}

#[test]
fn parse_rejects_malformed_expressions() {
    for e in [
        "",
        "a[",
        "a]",
        "(",
        "a +",
        "a b",
        "1 2",
        "'unterminated",
        "@",
        "a/",
        "a//",
        "f(,)",
        "f(1,)",
        "unknown-axis::a",
        "a:",
        "!",
        "1 ! 2",
        "a | ",
        "#",
    ] {
        assert!(Xpath::parse(e).is_err(), "{e:?} should not parse");
    }
}

#[test]
fn error_display_names_xpath() {
    assert!(Xpath::parse("a[")
        .unwrap_err()
        .to_string()
        .starts_with("XPath: "));
}

#[test]
fn source_is_kept() {
    assert_eq!(Xpath::parse("a/b").unwrap().source(), "a/b");
}

// --- lexer rules (§3.7) -------------------------------------------------------

#[test]
fn star_is_multiply_after_an_operand_and_a_name_test_otherwise() {
    assert_eq!(num("2 * 3"), 6.0);
    assert_eq!(nodes("<a><b>1</b><c>2</c></a>", "/a/*"), ["1", "2"]);
    assert_eq!(
        run("<a><b>3</b></a>", "/a/b * 2").unwrap().to_num(),
        6.0,
        "after a name, `*` multiplies"
    );
    assert_eq!(
        num("count(/*) * 5"),
        5.0,
        "`/*` is the top element, then `*` multiplies"
    );
}

#[test]
fn operator_names_are_names_where_no_operator_is_expected() {
    // `div`, `mod`, `and`, `or` are element names after `/`.
    assert_eq!(
        nodes(
            "<a><div>7</div><mod>8</mod><and>9</and><or>1</or></a>",
            "/a/div | /a/mod | /a/and | /a/or"
        ),
        ["7", "8", "9", "1"]
    );
    assert_eq!(num("6 div 3"), 2.0);
    assert_eq!(num("7 mod 4"), 3.0);
}

#[test]
fn a_minus_inside_a_name_is_part_of_the_name() {
    assert_eq!(nodes("<a><foo-bar>5</foo-bar></a>", "/a/foo-bar"), ["5"]);
    assert_eq!(num("5 - 2"), 3.0);
    assert!(Xpath::parse("a - b").is_ok());
}

#[test]
fn a_name_followed_by_a_paren_is_a_function_and_by_double_colon_an_axis() {
    assert_eq!(num("count(/a)"), 1.0, "the top element of <a/>");
    assert_eq!(num("count(/b)"), 0.0);
    assert_eq!(nodes("<a><b>1</b></a>", "/child::a/child::b"), ["1"]);
    assert!(fails("<a/>", "nosuch(1)").contains("unknown function"));
}

#[test]
fn numbers_accept_leading_and_trailing_dots() {
    assert_eq!(num(".5 + 1."), 1.5);
}

// --- node tests, axes, predicates ----------------------------------------------

#[test]
fn child_name_test_selects_matching_children() {
    assert_eq!(nodes(DOC, "/doc/ch/t"), ["one", "two"]);
    assert!(nodes(DOC, "/doc/nothing").is_empty());
}

#[test]
fn wildcard_selects_all_children_but_never_the_root() {
    assert_eq!(nodes("<a><b>1</b><c>2</c></a>", "/a/*"), ["1", "2"]);
    assert_eq!(num("count(/*)"), 1.0, "the top element, not the root");
    let two = "<a><b/></a>";
    assert!(nodes_at(two, &[0, 0], "parent::*/parent::*").is_empty());
}

#[test]
fn prefixed_name_test_uses_the_namespace_of_the_prefix() {
    let x = "<a><x:b>1</x:b><b>2</b></a>";
    assert_eq!(nodes(x, "/a/x:b"), ["1"]);
    assert_eq!(nodes(x, "/a/b"), ["2"]);
    assert_eq!(nodes(x, "/a/x:*"), ["1"]);
}

#[test]
fn undeclared_prefix_is_an_error() {
    assert!(fails("<a/>", "/bad:a").contains("prefix `bad`"));
    assert!(fails("<a/>", "/bad:*").contains("prefix `bad`"));
}

#[test]
fn unprefixed_name_uses_the_default_namespace_of_the_context() {
    let xml = "<a><x:b>1</x:b><b>2</b></a>";
    let node = build(xml);
    let mut ctx = Context::new(node, &prefixes);
    ctx.default_ns = Some("x".into());
    let v = Xpath::parse("/x:a/b").unwrap().evaluate(&ctx).unwrap();
    // `a` is in the empty namespace, so `/x:a` finds nothing.
    assert!(matches!(v, Value::NodeSet(ref n) if n.is_empty()));
    let v = Xpath::parse("/a/b").unwrap().evaluate(&ctx).unwrap();
    assert!(
        matches!(v, Value::NodeSet(ref n) if n.is_empty()),
        "a is in the empty namespace"
    );
    let v = Xpath::parse("/*/b").unwrap().evaluate(&ctx).unwrap();
    assert!(
        matches!(v, Value::NodeSet(ref n) if n.len() == 1),
        "b in x is found by an unprefixed name"
    );
}

#[test]
fn node_test_node_selects_everything_text_selects_nothing() {
    assert_eq!(
        num("count(/descendant-or-self::node())"),
        2.0,
        "the root and <a/>"
    );
    assert_eq!(nodes("<a><b>1</b></a>", "/a/node()"), ["1"]);
    assert!(nodes("<a><b>1</b></a>", "/a/text()").is_empty());
    assert!(nodes("<a><b>1</b></a>", "/a/comment()").is_empty());
    assert!(nodes("<a><b>1</b></a>", "/a/processing-instruction()").is_empty());
}

#[test]
fn absolute_path_starts_at_the_root_from_any_context() {
    assert_eq!(nodes_at(DOC, &[0, 1, 0], "/doc/ap"), ["x"]);
    assert_eq!(num("count(/)"), 1.0);
}

#[test]
fn relative_path_starts_at_the_context_node() {
    assert_eq!(nodes_at(DOC, &[0, 0], "t"), ["one"]);
    assert!(nodes_at(DOC, &[0, 0], "ap").is_empty());
}

#[test]
fn dot_and_dotdot() {
    assert_eq!(nodes_at(DOC, &[0, 0, 0], "."), ["one"]);
    assert_eq!(nodes_at(DOC, &[0, 0, 0], "../p"), ["1", "2"]);
    assert!(nodes("<a/>", "/..").is_empty(), "the root has no parent");
}

#[test]
fn double_slash_finds_descendants_at_any_depth() {
    assert_eq!(nodes(DOC, "//p"), ["1", "2", "3"]);
    assert_eq!(nodes(DOC, "/doc//t"), ["one", "two"]);
    assert!(nodes(DOC, "//nothing").is_empty());
}

#[test]
fn axis_child_descendant_and_or_self() {
    assert_eq!(run(DOC, "count(/doc/descendant::p)").unwrap().to_num(), 3.0);
    assert_eq!(nodes_at(DOC, &[0], "descendant::t"), ["one", "two"]);
    // doc, 2 ch, 2 t, 3 p and ap: nine elements.
    assert_eq!(
        run(DOC, "count(/doc/descendant-or-self::*)")
            .unwrap()
            .to_num(),
        9.0
    );
    assert!(nodes_at(DOC, &[0, 2], "descendant::*").is_empty());
}

#[test]
fn axis_parent_ancestor_and_or_self() {
    let at = [0, 0, 1];
    assert_eq!(nodes_at(DOC, &at, "parent::ch/t"), ["one"]);
    assert_eq!(nodes_at(DOC, &at, "ancestor::*").len(), 2);
    assert_eq!(nodes_at(DOC, &at, "ancestor-or-self::*").len(), 3);
    assert_eq!(nodes_at(DOC, &at, "ancestor::ch/t"), ["one"]);
    assert!(nodes_at(DOC, &[0], "ancestor::ch").is_empty());
}

#[test]
fn axis_self() {
    assert_eq!(nodes_at(DOC, &[0, 2], "self::ap"), ["x"]);
    assert!(nodes_at(DOC, &[0, 2], "self::ch").is_empty());
}

#[test]
fn axis_sibling_following_and_preceding() {
    let at = [0, 0, 1]; // the first <p>
    assert_eq!(nodes_at(DOC, &at, "following-sibling::p"), ["2"]);
    assert_eq!(nodes_at(DOC, &at, "preceding-sibling::t"), ["one"]);
    assert!(nodes_at(DOC, &at, "preceding-sibling::p").is_empty());
    assert_eq!(nodes_at(DOC, &at, "following::p"), ["2", "3"]);
    assert_eq!(nodes_at(DOC, &at, "following::ap"), ["x"]);
    assert_eq!(nodes_at(DOC, &[0, 1, 1], "preceding::p"), ["1", "2"]);
    assert!(nodes_at(DOC, &[0, 0, 0], "preceding::p").is_empty());
}

#[test]
fn following_and_preceding_exclude_descendants_and_ancestors() {
    assert!(!nodes_at(DOC, &[0, 0], "following::*")
        .iter()
        .any(|v| v == "onel2"));
    assert_eq!(nodes_at(DOC, &[0, 0], "following::t"), ["two"]);
    assert!(
        nodes_at(DOC, &[0, 0], "preceding::ch").is_empty(),
        "ancestors are not preceding"
    );
    assert!(nodes_at(DOC, &[0, 0], "following::ch/t").contains(&"two".to_string()));
}

#[test]
fn attribute_and_namespace_axes_select_nothing() {
    assert!(nodes(DOC, "/doc/@x").is_empty());
    assert!(nodes(DOC, "/doc/@*").is_empty());
    assert!(nodes(DOC, "/doc/namespace::*").is_empty());
}

#[test]
fn numeric_predicate_is_a_position() {
    assert_eq!(nodes(DOC, "/doc/ch[1]/p"), ["1", "2"]);
    assert_eq!(nodes(DOC, "/doc/ch[2]/p"), ["3"]);
    assert!(nodes(DOC, "/doc/ch[3]").is_empty());
    assert!(nodes(DOC, "/doc/ch[0]").is_empty());
}

#[test]
fn position_and_last_in_predicates() {
    assert_eq!(nodes(DOC, "/doc/ch[last()]/t"), ["two"]);
    assert_eq!(nodes(DOC, "/doc/ch/p[position()>1]"), ["2"]);
    assert_eq!(nodes(DOC, "/doc/ch/p[position()=last()]"), ["2", "3"]);
    assert_eq!(nodes(DOC, "/doc/ch/p[last()-1]"), ["1"]);
}

#[test]
fn boolean_predicate_filters() {
    assert_eq!(nodes(DOC, "/doc/ch[t='two']/p"), ["3"]);
    assert_eq!(nodes(DOC, "/doc/ch[p]/t"), ["one", "two"]);
    assert!(nodes(DOC, "/doc/ch[t='none']").is_empty());
    assert_eq!(nodes(DOC, "/doc/ch[p=2]/t"), ["one"]);
}

#[test]
fn chained_predicates_apply_in_turn() {
    assert_eq!(nodes(DOC, "/doc/ch/p[. > 1][1]"), ["2", "3"]);
    assert_eq!(nodes(DOC, "/doc/ch/p[1][. > 1]"), ["3"]);
}

#[test]
fn reverse_axis_positions_count_from_the_context() {
    // preceding-sibling::*[1] is the nearest one.
    assert_eq!(nodes_at(DOC, &[0, 0, 2], "preceding-sibling::*[1]"), ["1"]);
    assert_eq!(
        nodes_at(DOC, &[0, 0, 2], "preceding-sibling::*[last()]"),
        ["one"]
    );
    // (…)[1] is the first in document order.
    assert_eq!(
        nodes_at(DOC, &[0, 0, 2], "(preceding-sibling::*)[1]"),
        ["one"]
    );
}

#[test]
fn filter_expression_with_path_continuation() {
    assert_eq!(nodes(DOC, "(/doc/ch)[2]/t"), ["two"]);
    assert_eq!(nodes(DOC, "(/doc/ch)[1]//p"), ["1", "2"]);
    assert!(fails(DOC, "'str'[1]").contains("node-set"));
    assert!(fails(DOC, "(1)/a").contains("node-set"));
}

#[test]
fn union_merges_in_document_order_without_duplicates() {
    assert_eq!(nodes(DOC, "/doc/ap | /doc/ch/t"), ["one", "two", "x"]);
    assert_eq!(nodes(DOC, "/doc/ch/t | /doc/ch/t").len(), 2);
    assert!(fails(DOC, "/doc | 1").contains("node-set"));
}

// --- booleans and comparisons (§3.4) ---------------------------------------------

#[test]
fn or_and_short_circuit() {
    assert!(b("<a/>", "true() or nosuch()"));
    assert!(!b("<a/>", "false() and nosuch()"));
    assert!(fails("<a/>", "false() or nosuch()").contains("unknown function"));
    assert!(fails("<a/>", "true() and nosuch()").contains("unknown function"));
}

#[test]
fn and_binds_tighter_than_or_and_equality_tighter_than_and() {
    assert!(b("<a/>", "true() or false() and false()"));
    assert!(!b("<a/>", "(true() or false()) and false()"));
    assert!(b("<a/>", "1 = 1 and 2 = 2"));
}

#[test]
fn relational_operators_are_left_associative() {
    // (3 > 2) > 1 is false (§3.4).
    assert!(!b("<a/>", "3 > 2 > 1"));
    assert!(b("<a/>", "1 < 2"));
    assert!(b("<a/>", "2 <= 2"));
    assert!(b("<a/>", "3 >= 2"));
    assert!(!b("<a/>", "2 < 2"));
}

#[test]
fn equality_converts_to_a_common_type() {
    assert!(b("<a/>", "1 = '1'"));
    assert!(b("<a/>", "true() = 'x'"));
    assert!(b("<a/>", "'a' = 'a'"));
    assert!(!b("<a/>", "'a' = 'b'"));
    assert!(b("<a/>", "'a' != 'b'"));
    assert!(!b("<a/>", "true() = false()"));
    assert!(b("<a/>", "0 = false()"));
}

#[test]
fn nan_is_never_equal() {
    assert!(!b("<a/>", "0 div 0 = 0 div 0"));
    assert!(b("<a/>", "0 div 0 != 0 div 0"));
    assert!(!b("<a/>", "0 div 0 < 1"));
}

#[test]
fn node_set_comparisons_are_existential() {
    let d = "<a><n>1</n><n>2</n><m>2</m><m>3</m></a>";
    assert!(b(d, "/a/n = /a/m"), "2 is in both");
    assert!(b(d, "/a/n = 1"));
    assert!(b(d, "/a/n != 1"), "some node differs from 1");
    assert!(b(d, "/a/n = '2'"));
    assert!(!b(d, "/a/n = 5"));
    assert!(b(d, "/a/n < /a/m"));
    assert!(b(d, "3 > /a/n"));
    assert!(!b(d, "/a/m < 1"));
    assert!(b(d, "/a/n = true()"), "a non-empty set is true");
    assert!(!b(d, "/a/zz = true()"));
    assert!(b(d, "/a/zz = false()"));
}

#[test]
fn empty_node_set_compares_false_with_everything() {
    assert!(!b("<a/>", "/a/zz = 1"));
    assert!(!b("<a/>", "/a/zz != 1"));
    assert!(!b("<a/>", "/a/zz = /a/yy"));
}

// --- numbers (§3.5) ---------------------------------------------------------------

#[test]
fn arithmetic_operators() {
    assert_eq!(num("1 + 2"), 3.0);
    assert_eq!(num("5 - 7"), -2.0);
    assert_eq!(num("3 * 4"), 12.0);
    assert_eq!(num("7 div 2"), 3.5);
    assert_eq!(num("2 + 3 * 4"), 14.0);
    assert_eq!(num("(2 + 3) * 4"), 20.0);
    assert_eq!(num("- 3"), -3.0);
    assert_eq!(num("--3"), 3.0);
}

#[test]
fn mod_truncates_toward_zero() {
    assert_eq!(num("5 mod 2"), 1.0);
    assert_eq!(num("5 mod -2"), 1.0);
    assert_eq!(num("-5 mod 2"), -1.0);
    assert_eq!(num("-5 mod -2"), -1.0);
}

#[test]
fn division_by_zero_is_infinity_or_nan() {
    assert_eq!(num("1 div 0"), f64::INFINITY);
    assert_eq!(num("-1 div 0"), f64::NEG_INFINITY);
    assert!(num("0 div 0").is_nan());
}

#[test]
fn arithmetic_on_non_numbers_gives_nan() {
    assert!(num("'abc' + 1").is_nan());
    assert_eq!(num("'2' + 1"), 3.0);
    assert_eq!(num("true() + 1"), 2.0);
}

// --- variables ---------------------------------------------------------------------

#[test]
fn a_variable_reference_is_an_error() {
    assert!(fails("<a/>", "$x").contains("not bound"));
    assert!(Xpath::parse("$x").is_ok());
}

// --- node set functions (§4.1) ------------------------------------------------------

#[test]
fn count() {
    assert_eq!(num("count(//p)"), 0.0);
    assert_eq!(run(DOC, "count(//p)").unwrap().to_num(), 3.0);
    assert!(fails(DOC, "count(1)").contains("node-set"));
    assert!(fails(DOC, "count()").contains("takes 1"));
}

#[test]
fn last_and_position_outside_a_predicate() {
    assert_eq!(num("position()"), 1.0);
    assert_eq!(num("last()"), 1.0);
    assert!(fails("<a/>", "last(1)").contains("takes 0"));
}

#[test]
fn id_selects_nothing() {
    assert!(nodes(DOC, "id('x')").is_empty());
    assert!(fails(DOC, "id()").contains("takes 1"));
}

#[test]
fn local_name_namespace_uri_and_name() {
    let x = "<a><x:b>1</x:b></a>";
    assert_eq!(s(x, "local-name(/a/x:b)"), "b");
    assert_eq!(s(x, "namespace-uri(/a/x:b)"), "x");
    assert_eq!(s(x, "name(/a/x:b)"), "x:b");
    assert_eq!(s(x, "name(/a)"), "a");
    assert_eq!(
        s(x, "local-name(/zz)"),
        "",
        "an empty set gives an empty string"
    );
    assert_eq!(s(x, "name(/)"), "", "the root has no name");
    assert_eq!(run_at(x, &[0], "local-name()").unwrap().to_str(), "a");
    assert!(fails(x, "local-name('s')").contains("node-set"));
}

// --- string functions (§4.2) ---------------------------------------------------------

#[test]
fn string() {
    assert_eq!(s("<a><b>x</b><b>y</b></a>", "string(/a/b)"), "x");
    assert_eq!(s("<a/>", "string(/a/zz)"), "");
    assert_eq!(s("<a/>", "string(1)"), "1");
    assert_eq!(s("<a/>", "string(1.5)"), "1.5");
    assert_eq!(s("<a/>", "string(-0.5)"), "-0.5");
    assert_eq!(s("<a/>", "string(0 div 0)"), "NaN");
    assert_eq!(s("<a/>", "string(1 div 0)"), "Infinity");
    assert_eq!(s("<a/>", "string(-1 div 0)"), "-Infinity");
    assert_eq!(s("<a/>", "string(-0)"), "0");
    assert_eq!(s("<a/>", "string(true())"), "true");
    assert_eq!(s("<a/>", "string(false())"), "false");
    assert_eq!(
        run_at("<a>ctx</a>", &[0], "string()").unwrap().to_str(),
        "ctx"
    );
    assert!(fails("<a/>", "string(1, 2)").contains("takes 0 to 1"));
}

#[test]
fn concat() {
    assert_eq!(s("<a/>", "concat('a', 'b', 1)"), "ab1");
    assert!(fails("<a/>", "concat('a')").contains("at least 2"));
}

#[test]
fn starts_with_and_contains() {
    assert!(b("<a/>", "starts-with('hello', 'he')"));
    assert!(!b("<a/>", "starts-with('hello', 'lo')"));
    assert!(b("<a/>", "starts-with('x', '')"));
    assert!(b("<a/>", "contains('hello', 'ell')"));
    assert!(!b("<a/>", "contains('hello', 'z')"));
    assert!(fails("<a/>", "contains('a')").contains("takes 2"));
}

#[test]
fn substring_before_and_after() {
    assert_eq!(s("<a/>", "substring-before('1999/04/01', '/')"), "1999");
    assert_eq!(s("<a/>", "substring-after('1999/04/01', '/')"), "04/01");
    assert_eq!(s("<a/>", "substring-after('1999/04/01', '19')"), "99/04/01");
    assert_eq!(s("<a/>", "substring-before('abc', 'z')"), "");
    assert_eq!(s("<a/>", "substring-after('abc', 'z')"), "");
}

#[test]
fn substring_follows_the_spec_examples() {
    assert_eq!(s("<a/>", "substring('12345', 2, 3)"), "234");
    assert_eq!(s("<a/>", "substring('12345', 2)"), "2345");
    assert_eq!(s("<a/>", "substring('12345', 1.5, 2.6)"), "234");
    assert_eq!(s("<a/>", "substring('12345', 0, 3)"), "12");
    assert_eq!(s("<a/>", "substring('12345', 0 div 0, 3)"), "");
    assert_eq!(s("<a/>", "substring('12345', 1, 0 div 0)"), "");
    assert_eq!(s("<a/>", "substring('12345', -42, 1 div 0)"), "12345");
    assert_eq!(s("<a/>", "substring('12345', -1 div 0, 1 div 0)"), "");
    assert!(fails("<a/>", "substring('a')").contains("takes 2 to 3"));
}

#[test]
fn string_length_counts_characters() {
    assert_eq!(num("string-length('abc')"), 3.0);
    assert_eq!(num("string-length('한국')"), 2.0);
    assert_eq!(num("string-length('')"), 0.0);
    assert_eq!(
        run_at("<a>four</a>", &[0], "string-length()")
            .unwrap()
            .to_num(),
        4.0
    );
}

#[test]
fn normalize_space() {
    assert_eq!(s("<a/>", "normalize-space('  a   b \t c ')"), "a b c");
    assert_eq!(s("<a/>", "normalize-space('')"), "");
    assert_eq!(
        run_at("<a>  x   y </a>", &[0], "normalize-space()")
            .unwrap()
            .to_str(),
        "x y"
    );
}

#[test]
fn translate() {
    assert_eq!(s("<a/>", "translate('bar', 'abc', 'ABC')"), "BAr");
    assert_eq!(s("<a/>", "translate('--aaa--', 'abc-', 'ABC')"), "AAA");
    assert_eq!(
        s("<a/>", "translate('aa', 'aa', 'xy')"),
        "xx",
        "the first occurrence decides"
    );
    assert_eq!(s("<a/>", "translate('abc', 'a', 'xyz')"), "xbc");
    assert!(fails("<a/>", "translate('a', 'b')").contains("takes 3"));
}

// --- boolean functions (§4.3) ---------------------------------------------------------

#[test]
fn boolean_conversion() {
    assert!(b("<a/>", "boolean(1)"));
    assert!(!b("<a/>", "boolean(0)"));
    assert!(!b("<a/>", "boolean(0 div 0)"));
    assert!(b("<a/>", "boolean('x')"));
    assert!(!b("<a/>", "boolean('')"));
    assert!(b("<a><b/></a>", "boolean(/a/b)"));
    assert!(!b("<a/>", "boolean(/a/b)"));
}

#[test]
fn not_true_false() {
    assert!(b("<a/>", "not(false())"));
    assert!(!b("<a/>", "not(true())"));
    assert!(b("<a/>", "not(/a/zz)"));
    assert!(b("<a/>", "true()"));
    assert!(!b("<a/>", "false()"));
    assert!(fails("<a/>", "not()").contains("takes 1"));
    assert!(fails("<a/>", "true(1)").contains("takes 0"));
}

#[test]
fn lang_is_false_without_xml_lang() {
    assert!(!b("<a/>", "lang('en')"));
    assert!(fails("<a/>", "lang()").contains("takes 1"));
}

// --- number functions (§4.4) ------------------------------------------------------------

#[test]
fn number_conversion() {
    assert_eq!(num("number('12')"), 12.0);
    assert_eq!(num("number(' -3.5 ')"), -3.5);
    assert_eq!(num("number('.5')"), 0.5);
    assert_eq!(num("number('5.')"), 5.0);
    assert_eq!(num("number(true())"), 1.0);
    assert_eq!(num("number(false())"), 0.0);
    for bad in ["", "abc", "1e3", "+1", "1 2", "--1", ".", "-", "0x10"] {
        assert!(num(&format!("number('{bad}')")).is_nan(), "{bad:?}");
    }
    assert_eq!(
        run("<a><b> 7 </b></a>", "number(/a/b)").unwrap().to_num(),
        7.0
    );
    assert_eq!(run_at("<a>9</a>", &[0], "number()").unwrap().to_num(), 9.0);
}

#[test]
fn sum() {
    assert_eq!(run(DOC, "sum(//p)").unwrap().to_num(), 6.0);
    assert_eq!(num("sum(/zz)"), 0.0);
    assert!(run("<a><b>x</b></a>", "sum(/a/b)")
        .unwrap()
        .to_num()
        .is_nan());
    assert!(fails("<a/>", "sum(1)").contains("node-set"));
}

#[test]
fn floor_ceiling_round() {
    assert_eq!(num("floor(2.7)"), 2.0);
    assert_eq!(num("floor(-2.1)"), -3.0);
    assert_eq!(num("ceiling(2.1)"), 3.0);
    assert_eq!(num("ceiling(-2.7)"), -2.0);
    assert_eq!(num("round(2.5)"), 3.0);
    assert_eq!(num("round(-2.5)"), -2.0);
    assert_eq!(num("round(2.4)"), 2.0);
    assert_eq!(num("round(-0.5)"), 0.0);
    assert!(num("round(-0.5)").is_sign_negative(), "negative zero");
    assert!(num("round(0 div 0)").is_nan());
    assert_eq!(num("round(1 div 0)"), f64::INFINITY);
    assert!(fails("<a/>", "floor()").contains("takes 1"));
}

// --- a library of extra functions -----------------------------------------------------------

struct Lib;

impl Library<T> for Lib {
    fn call(
        &self,
        name: &str,
        args: &[Value<T>],
        ctx: &Context<'_, T>,
    ) -> Option<Result<Value<T>, XPathError>> {
        match name {
            "twice" => Some(Ok(Value::Num(args.first()?.to_num() * 2.0))),
            "cur" => Some(Ok(Value::NodeSet(vec![ctx.current.clone()]))),
            _ => None,
        }
    }
}

#[test]
fn library_functions_are_called_and_core_functions_win() {
    let node = build("<a>4</a>");
    let mut ctx = Context::new(node.children()[0].clone(), &prefixes);
    ctx.library = Some(&Lib);
    let ev = |e: &str| Xpath::parse(e).unwrap().evaluate(&ctx);
    assert_eq!(ev("twice(21)").unwrap().to_num(), 42.0);
    assert_eq!(ev("string(cur())").unwrap().to_str(), "4");
    assert_eq!(
        ev("count(.)").unwrap().to_num(),
        1.0,
        "core function still works"
    );
    assert!(ev("other(1)").unwrap_err().0.contains("unknown function"));
}

#[test]
fn current_is_the_initial_context_node_while_a_predicate_moves_the_context() {
    let root = build(DOC);
    let ch2 = root.children()[0].children()[1].clone();
    let mut ctx = Context::new(ch2, &prefixes);
    ctx.library = Some(&Lib);
    let v = Xpath::parse("/doc/ch[t = string(cur()/t)]/p")
        .unwrap()
        .evaluate(&ctx)
        .unwrap();
    assert!(matches!(v, Value::NodeSet(ref n) if n.len() == 1 && n[0].string_value() == "3"));
}

#[test]
fn evaluate_bool_converts_the_result() {
    let root = build("<a><b/></a>");
    let ctx = Context::new(root, &prefixes);
    assert!(Xpath::parse("/a/b").unwrap().evaluate_bool(&ctx).unwrap());
    assert!(!Xpath::parse("/a/c").unwrap().evaluate_bool(&ctx).unwrap());
    assert!(Xpath::parse("nosuch()")
        .unwrap()
        .evaluate_bool(&ctx)
        .is_err());
}

#[test]
fn document_order_follows_the_tree() {
    let root = build(DOC);
    let ps = root.children()[0].children()[0].children();
    assert!(ps[0].order() < ps[1].order());
    assert!(root.order() < ps[0].order(), "an ancestor comes first");
    assert_eq!(root.order(), Vec::<usize>::new());
}
