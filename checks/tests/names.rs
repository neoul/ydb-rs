//! The names in the source code (AGENTS.md: a name of the form `x_of` is for a free function,
//! and a function `is_x` or `has_x` gives a `bool` and changes nothing).

use std::path::{Path, PathBuf};

use repo_checks::{misnamed_predicates, predicate_problem, signatures, x_of_method, x_of_methods};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

#[test]
fn no_method_of_the_repository_has_a_name_of_the_form_x_of() {
    let problems = x_of_methods(&root());
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn a_method_named_x_of_is_found() {
    for line in [
        "    fn peer_of(&self, conn: u64) -> Option<String> {",
        "    pub fn subs_of<'a>(&'a self, keyword: &'a str) {",
        "    pub(crate) fn tree_of(&mut self, sub: u64) {",
        "    fn into_of(self) {",
    ] {
        assert!(x_of_method(line).is_some(), "{line}");
    }
    assert_eq!(x_of_method("    fn peer_of(&self) {"), Some("peer_of"));
}

#[test]
fn a_free_function_named_x_of_and_other_methods_are_not_found() {
    for line in [
        "fn node_of(value: &Value) -> Node {",
        "pub(crate) fn value_of(node: &Node) -> Value {",
        "    fn edits_from_tree(&self, tree: &Node) {",
        "    let mount_of = |p: &Path| mounts.find(p);",
        "    fn offset(&self) {",
        r#"        "    fn peer_of(&self) {","#,
    ] {
        assert_eq!(x_of_method(line), None, "{line}");
    }
}

#[test]
fn a_declaration_on_more_than_one_line_is_one_signature() {
    let text = "impl S {\n    fn text_of(\n        &self,\n        ty: &Type,\n    ) -> Option<String> {\n        None\n    }\n}\nfn one(a: u8) -> u8 {\n";
    let all = signatures(text);
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[0].0, 2);
    assert_eq!(x_of_method(&all[0].1), Some("text_of"));
    assert_eq!(all[1], (9, "fn one(a: u8) -> u8 {".to_owned()));
}

#[test]
fn a_line_without_a_declaration_is_no_signature() {
    let text = "    let f = 1;\n    // a fn in a comment\n    call(fn_name);\n";
    assert!(signatures(text).is_empty(), "{:?}", signatures(text));
}

#[test]
fn no_function_of_the_repository_named_is_x_or_has_x_does_other_work() {
    let problems = misnamed_predicates(&root());
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn a_function_named_is_x_or_has_x_that_gives_a_bool_is_accepted() {
    for line in [
        "    fn is_empty(&self) -> bool {",
        "pub(crate) fn has_config(node: &Node) -> bool {",
        "    fn is_human_readable(&self) -> bool;",
        "fn is_root(path: &str) -> Result<bool> {",
        "fn is_root(path: &str) -> Result<bool, String> {",
        "fn is_file(path: &Path) -> io::Result<bool> {",
        "fn is_same<T>(a: &T, b: &T) -> bool where T: PartialEq, {",
        "    fn is_ok(&self) -> bool { true }",
        "    fn is_set(&self) -> bool; // of the trait",
        "    fn island(&mut self) -> u8 {",
        "    fn hash(&mut self) {",
        "    pub fn check_name(&self) -> Result<(), String> {",
    ] {
        assert_eq!(predicate_problem(line), None, "{line}");
    }
}

#[test]
fn a_function_named_is_x_or_has_x_with_other_work_is_found() {
    for line in [
        "    fn is_valid(&self) -> Result<(), String> {",
        "    fn has_owner(&self) -> Option<&str> {",
        "    fn is_ready(&mut self) -> bool {",
        "fn has_txn(&self) {",
        "    fn is_list( &self, at: &Path, ) -> (bool, bool) {",
        "fn is_all(list: &[u8]) -> Result<Vec<bool>, String> {",
    ] {
        assert!(predicate_problem(line).is_some(), "{line}");
    }
}

#[test]
fn a_semicolon_in_the_type_of_a_parameter_does_not_end_the_signature() {
    let text = "fn is_zero(\n    key: &[u8; 32],\n    other: u8,\n) -> bool {\n    true\n}\n";
    let all = signatures(text);
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(
        all[0].1,
        "fn is_zero( key: &[u8; 32], other: u8, ) -> bool {"
    );
    assert_eq!(predicate_problem(&all[0].1), None);
}

#[test]
fn a_declaration_without_an_end_in_the_text_is_a_signature_to_the_last_line() {
    let all = signatures("fn is_cut(\n    a: u8,\n");
    assert_eq!(all, vec![(1, "fn is_cut( a: u8,".to_owned())]);
    assert!(predicate_problem(&all[0].1).is_some());
}
