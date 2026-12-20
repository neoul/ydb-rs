//! The names in the source code (AGENTS.md: a name of the form `x_of` is for a free function).

use std::path::{Path, PathBuf};

use repo_checks::{x_of_method, x_of_methods};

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
