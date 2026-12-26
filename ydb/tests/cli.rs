//! The command `ydb`, run as a user runs it.

use std::io::Write;
use std::process::{Command, Output, Stdio};

fn ydb(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ydb"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

const MODULE: &str = "module m {\n  yang-version 1.1;\n  namespace \"urn:m\";\n  prefix m;\n  container c { leaf x { type uint8; } }\n}\n";

fn module_file(test: &str) -> String {
    let d = std::env::temp_dir().join(format!("ydb-cli-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let f = d.join("m.yang");
    std::fs::write(&f, MODULE).unwrap();
    f.display().to_string()
}

#[test]
fn without_modules_any_data_is_kept() {
    let out = ydb(&["-i", "--read", "/a/b"], "a: {b: 1}\n");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "1");
    let out = ydb(&["--lenient-schema", "-i", "--read", "/a/b"], "a: {b: 1}\n");
    assert!(out.status.success(), "{}", text(&out.stderr));
}

#[test]
fn with_a_module_data_it_does_not_define_is_refused() {
    let m = module_file("strict");
    let out = ydb(&["-y", &m, "-i"], "other: 1\n");
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("not defined"),
        "{}",
        text(&out.stderr)
    );
    // A value of the wrong type is refused too.
    let out = ydb(&["-y", &m, "-i"], "c: {x: 300}\n");
    assert!(!out.status.success());
    // With `--lenient`, the data that the module does not define is kept.
    let out = ydb(
        &["-y", &m, "--lenient", "-i", "--read", "/other"],
        "other: 1\n",
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "1");
}

#[test]
fn remove_takes_a_node_away_and_accepts_a_path_without_a_node() {
    let out = ydb(&["-i", "--remove", "/a/b", "--dump"], "a: {b: 1, c: 2}\n");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "a:\n  c: 2");
    // `remove` is not an error without a node, as in `ypeer remove`
    let out = ydb(&["-i", "--remove", "/a/x", "-d"], "a: {b: 1}\n");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout).trim(), "a:\n  b: 1");
}

#[test]
fn the_former_names_delete_and_summary_are_unknown_options() {
    for old in [&["--delete", "/a"][..], &["--summary"], &["-s"]] {
        let out = ydb(old, "");
        assert!(!out.status.success(), "{old:?}");
        let e = text(&out.stderr);
        assert!(e.contains("unknown option"), "{e}");
    }
    // `--remove` needs its path
    let out = ydb(&["--remove"], "");
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("--remove needs a value"));
}
