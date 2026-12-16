//! The command `yyang` (docs/yyang-design.md), run as a user runs it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn yyang(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_yyang"))
        .args(args)
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn module(name: &str, imports: &str, body: &str) -> String {
    format!(
        "module {name} {{\n  yang-version 1.1;\n  namespace \"urn:{name}\";\n  prefix {name};\n  {imports}\n{body}\n}}\n"
    )
}

/// A new directory with the modules `files` (name, text).
fn dir(test: &str, files: &[(&str, String)]) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ydb-yyang-{}-{test}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for (n, text) in files {
        std::fs::write(d.join(format!("{n}.yang")), text).unwrap();
    }
    d
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn base() -> (&'static str, String) {
    (
        "base",
        module("base", "", "  typedef small { type uint8; }"),
    )
}

fn user() -> (&'static str, String) {
    (
        "user",
        module(
            "user",
            "import base { prefix b; }",
            "  feature extra;\n  container c {\n    leaf x { type b:small; }\n    leaf y { if-feature extra; type string; }\n  }",
        ),
    )
}

// -- check ----------------------------------------------------------------------------

#[test]
fn check_of_a_directory_loads_each_module() {
    let d = dir("dir-ok", &[base(), user()]);
    let o = yyang(&["check", s(&d)]);
    assert!(o.status.success(), "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(
        text.contains(&format!("ok {}", s(&d.join("base.yang")))),
        "{text}"
    );
    assert!(
        text.contains(&format!("ok {}", s(&d.join("user.yang")))),
        "{text}"
    );
    assert!(
        text.contains("2 files: 2 ok, 0 with warnings, 0 failed"),
        "{text}"
    );
}

#[test]
fn check_finds_imports_in_the_search_path() {
    let lib = dir("path-lib", &[base()]);
    let d = dir("path-user", &[user()]);
    let file = d.join("user.yang");
    // Without the directory of `base`, the import fails.
    let o = yyang(&["check", s(&file)]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        out(&o).contains(&format!("FAIL {}", s(&file))),
        "{}",
        out(&o)
    );
    assert!(
        out(&o).contains("1 files: 0 ok, 0 with warnings, 1 failed"),
        "{}",
        out(&o)
    );
    let o = yyang(&["check", s(&file), "-p", s(&lib)]);
    assert!(o.status.success(), "{}{}", out(&o), err(&o));
}

#[test]
fn a_warning_that_a_strict_load_accepts_gives_success() {
    let body = "  leaf x {\n    type string { pattern \"(\"; }\n  }";
    let d = dir("not-enforced", &[("m", module("m", "", body))]);
    let o = yyang(&["check", s(&d)]);
    assert!(o.status.success(), "{}{}", out(&o), err(&o));
    let text = out(&o);
    assert!(
        text.contains(&format!("warn {}: 1 warning(s)", s(&d.join("m.yang")))),
        "{text}"
    );
    assert!(text.contains("PatternNotEnforced (NotEnforced)"), "{text}");
}

#[test]
fn a_warning_that_a_strict_load_refuses_gives_failure() {
    let body = "  container c { uses nope; }";
    let d = dir("unresolved", &[("m", module("m", "", body))]);
    let o = yyang(&["check", s(&d)]);
    assert_eq!(o.status.code(), Some(1), "{}", out(&o));
    let text = out(&o);
    assert!(text.contains("UnknownGrouping (Unresolved)"), "{text}");
    assert!(
        !text.contains("m:6:"),
        "without -v, no warning text: {text}"
    );
    // With -v, each warning with its module and line.
    let o = yyang(&["check", "-v", s(&d)]);
    assert!(out(&o).contains("m:6:"), "{}", out(&o));
}

#[test]
fn check_of_a_path_that_does_not_exist_fails() {
    let o = yyang(&["check", "/nothere/x.yang"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(out(&o).contains("FAIL /nothere/x.yang"), "{}", out(&o));
}

// -- tree -----------------------------------------------------------------------------

#[test]
fn tree_prints_the_modules() {
    let d = dir("tree", &[base(), user()]);
    let o = yyang(&["tree", s(&d.join("user.yang"))]);
    assert!(o.status.success(), "{}", err(&o));
    let text = out(&o);
    assert!(text.contains("module: user"), "{text}");
    assert!(text.contains("+--rw c"), "{text}");
    assert!(text.contains("y?"), "every feature is on: {text}");
}

#[test]
fn tree_with_features_shows_only_their_nodes() {
    let d = dir("tree-features", &[base(), user()]);
    let o = yyang(&["tree", s(&d.join("user.yang")), "--features", "user:"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(!out(&o).contains("y?"), "{}", out(&o));
    let o = yyang(&["tree", s(&d.join("user.yang")), "--features", "user:extra"]);
    assert!(out(&o).contains("y?"), "{}", out(&o));
    // A module that is not loaded.
    let o = yyang(&["tree", s(&d.join("user.yang")), "--features", "nope:x"]);
    assert_eq!(o.status.code(), Some(1));
    assert!(err(&o).contains("nope"), "{}", err(&o));
}

#[test]
fn tree_prints_the_warnings_on_stderr_and_fails_for_a_strict_class() {
    let body = "  container c { uses nope; leaf ok { type string; } }";
    let d = dir("tree-warn", &[("m", module("m", "", body))]);
    let o = yyang(&["tree", s(&d.join("m.yang"))]);
    assert_eq!(o.status.code(), Some(1));
    assert!(
        out(&o).contains("+--rw ok"),
        "the tree of what resolved: {}",
        out(&o)
    );
    assert!(err(&o).contains("nope"), "{}", err(&o));
    let o = yyang(&["tree", "/nothere/x.yang"]);
    assert_eq!(o.status.code(), Some(1));
}

// -- the command line -----------------------------------------------------------------

#[test]
fn help_prints_the_usage() {
    let o = yyang(&["--help"]);
    assert!(o.status.success());
    assert!(out(&o).contains("yyang check"), "{}", out(&o));
}

#[test]
fn a_wrong_command_line_gives_2() {
    for args in [
        &[][..],
        &["nope"][..],
        &["check"][..],
        &["tree"][..],
        &["check", "--nope", "x"][..],
        &["check", "x", "-p"][..],
        &["tree", "x", "--features", "nocolon"][..],
    ] {
        let o = yyang(args);
        assert_eq!(o.status.code(), Some(2), "{args:?}: {}", err(&o));
        assert!(err(&o).contains("usage"), "{args:?}: {}", err(&o));
    }
}
