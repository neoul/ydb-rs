//! A `SchemaSet` from the texts of its modules (docs/yang-library-design.md, "SchemaSet").
//! A peer gets the texts from the hub and has no files.

use std::path::{Path as FsPath, PathBuf};

use ydb::schema::ModuleSource;
use ydb::{Error, Node, Path, SchemaSet};

const A: &str = "module a {
  yang-version 1.1;
  namespace urn:a;
  prefix a;
  import b { prefix b; }
  include a-sub;
  revision 2024-02-01;
  container top { uses extra; leaf y { type b:small; } }
}
";

const A_SUB: &str = "submodule a-sub {
  yang-version 1.1;
  belongs-to a { prefix a; }
  revision 2024-01-01;
  grouping extra { leaf x { type uint8; } }
}
";

const B: &str = "module b {
  namespace urn:b;
  prefix b;
  revision 2020-01-01;
  typedef small { type uint8 { range 0..9; } }
}
";

/// A new directory with the files `(name, text)`.
fn dir(test: &str, files: &[(&str, &str)]) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ydb-schema-text-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    for (name, text) in files {
        std::fs::write(d.join(name), text).unwrap();
    }
    d
}

fn from_files(d: &FsPath) -> SchemaSet {
    let mut s = SchemaSet::new();
    s.load_file(d.join("a.yang")).unwrap();
    s
}

fn xml(s: &SchemaSet) -> String {
    let data = Node::from_yaml("top: {x: 1, y: 2}").unwrap();
    s.to_xml(&data, &Path::parse("/").unwrap()).unwrap()
}

fn names(s: &SchemaSet) -> Vec<(String, String)> {
    s.modules()
        .iter()
        .map(|m| (m.name.clone(), m.namespace.clone()))
        .collect()
}

fn texts(s: &SchemaSet) -> Vec<(String, Option<String>, bool, String)> {
    s.module_texts()
        .into_iter()
        .map(|m: ModuleSource<'_>| {
            (
                m.name.to_owned(),
                m.revision.map(str::to_owned),
                m.submodule,
                m.text.to_owned(),
            )
        })
        .collect()
}

#[test]
fn a_schema_from_texts_compiles_as_from_files() {
    let d = dir(
        "same",
        &[("a.yang", A), ("a-sub.yang", A_SUB), ("b.yang", B)],
    );
    let files = from_files(&d);
    std::fs::remove_dir_all(&d).unwrap();
    let mut given = SchemaSet::new();
    // the submodule comes before its module
    assert_eq!(given.add_text(A_SUB).unwrap(), "a-sub");
    assert_eq!(given.add_text(B).unwrap(), "b");
    assert_eq!(given.add_text(A).unwrap(), "a");
    given.load_module("a").unwrap();
    assert_eq!(names(&given), names(&files));
    assert_eq!(xml(&given), xml(&files));
}

#[test]
fn a_missing_import_of_a_text_fails_as_a_missing_file() {
    let mut s = SchemaSet::new();
    s.add_text(A).unwrap();
    s.add_text(A_SUB).unwrap();
    match s.load_module("a") {
        Err(Error::ModuleNotFound { name, .. }) => assert_eq!(name, "b"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn add_text_refuses_a_text_without_a_module() {
    let mut s = SchemaSet::new();
    assert!(matches!(
        s.add_text("leaf x { type string; }"),
        Err(Error::Schema { .. })
    ));
    assert!(s.add_text("module {").is_err());
    assert!(s.module_texts().is_empty());
}

#[test]
fn the_texts_of_the_loaded_modules_and_submodules_are_kept() {
    let d = dir(
        "kept",
        &[("a.yang", A), ("a-sub.yang", A_SUB), ("b.yang", B)],
    );
    let s = from_files(&d);
    std::fs::remove_dir_all(&d).unwrap();
    assert_eq!(
        texts(&s),
        vec![
            ("a".into(), Some("2024-02-01".into()), false, A.into()),
            (
                "a-sub".into(),
                Some("2024-01-01".into()),
                true,
                A_SUB.into()
            ),
            ("b".into(), Some("2020-01-01".into()), false, B.into()),
        ]
    );
}

#[test]
fn a_given_text_wins_over_a_file_in_the_search_path() {
    let d = dir("wins", &[("b.yang", &B.replace("urn:b", "urn:file"))]);
    let mut s = SchemaSet::new();
    s.add_search_path(&d);
    s.add_text(A).unwrap();
    s.add_text(A_SUB).unwrap();
    s.add_text(&B.replace("urn:b", "urn:text")).unwrap();
    s.load_module("a").unwrap();
    std::fs::remove_dir_all(&d).unwrap();
    let b = s.modules().iter().find(|m| m.name == "b").unwrap();
    assert_eq!(b.namespace, "urn:text");
}

#[test]
fn the_newest_or_the_asked_revision_of_a_text_is_loaded() {
    let c = |rev: &str, ns: &str| {
        format!(
            "module c {{ namespace {ns}; prefix c; revision {rev}; leaf v {{ type string; }} }}"
        )
    };
    let mut s = SchemaSet::new();
    s.add_text(&c("2020-01-01", "urn:old")).unwrap();
    s.add_text(&c("2021-01-01", "urn:new")).unwrap();
    s.load_module("c").unwrap();
    assert_eq!(s.modules()[0].revision.as_deref(), Some("2021-01-01"));

    let mut s = SchemaSet::new();
    s.add_text(&c("2021-01-01", "urn:new")).unwrap();
    s.add_text(&c("2020-01-01", "urn:old")).unwrap();
    s.add_text(
        "module d { namespace urn:d; prefix d; import c { prefix c; revision-date 2020-01-01; } }",
    )
    .unwrap();
    s.load_module("d").unwrap();
    let c = s.modules().iter().find(|m| m.name == "c").unwrap();
    assert_eq!(c.revision.as_deref(), Some("2020-01-01"));
}

#[test]
fn a_failed_load_from_texts_changes_nothing() {
    let mut s = SchemaSet::new();
    s.add_text("module x { namespace urn:x; prefix x; leaf v { type string; } }")
        .unwrap();
    s.load_module("x").unwrap();
    s.add_text(A).unwrap();
    s.add_text(A_SUB).unwrap();
    assert!(s.load_module("a").is_err());
    assert_eq!(names(&s), vec![("x".into(), "urn:x".into())]);
    // the given texts stay for the next load
    s.add_text(B).unwrap();
    s.load_module("a").unwrap();
    assert_eq!(s.modules().len(), 3);
}

const DEV: &str = "module dev {
  namespace urn:dev;
  prefix d;
  import a { prefix x; }
  deviation /x:top/x:y { deviate not-supported; }
}
";

fn module<'a>(s: &'a SchemaSet, name: &str) -> &'a ydb::schema::ModuleInfo {
    s.modules().iter().find(|m| m.name == name).unwrap()
}

fn given(texts: &[&str]) -> SchemaSet {
    let mut s = SchemaSet::new();
    for t in texts {
        s.add_text(t).unwrap();
    }
    s
}

#[test]
fn module_info_lists_the_submodules() {
    let mut s = given(&[A, A_SUB, B]);
    s.load_module("a").unwrap();
    assert_eq!(
        module(&s, "a").submodules,
        vec![("a-sub".to_owned(), Some("2024-01-01".to_owned()))]
    );
    assert!(module(&s, "b").submodules.is_empty());
}

#[test]
fn module_info_lists_the_modules_that_deviate_it() {
    let mut s = given(&[A, A_SUB, B, DEV]);
    s.load_module("a").unwrap();
    assert!(module(&s, "a").deviations.is_empty());
    s.load_module("dev").unwrap();
    assert_eq!(module(&s, "a").deviations, vec!["dev".to_owned()]);
    assert!(module(&s, "b").deviations.is_empty());
    assert!(module(&s, "dev").deviations.is_empty());
}

#[test]
fn only_the_named_modules_are_implemented() {
    let d = dir(
        "implemented",
        &[("a.yang", A), ("a-sub.yang", A_SUB), ("b.yang", B)],
    );
    let mut s = from_files(&d);
    std::fs::remove_dir_all(&d).unwrap();
    assert!(module(&s, "a").implemented);
    assert!(!module(&s, "b").implemented);
    s.load_module("b").unwrap();
    assert!(module(&s, "b").implemented);
}

#[test]
fn a_failed_load_marks_no_module_implemented() {
    let mut s = given(&[A, A_SUB, B]);
    s.load_module("a").unwrap();
    // `c` imports `b` and a module that is not there
    s.add_text(
        "module c { namespace urn:c; prefix c; import b { prefix b; } import none { prefix n; } }",
    )
    .unwrap();
    assert!(s.load_module("c").is_err());
    assert!(s.load_module("nothing").is_err());
    assert!(!module(&s, "b").implemented);
    assert!(s.modules().iter().all(|m| m.name != "c"));
}

#[test]
fn an_import_with_another_revision_takes_the_newest_given_text_as_from_files() {
    // the hub loads the newest file when no file has the asked revision
    let c = "module c { namespace urn:c; prefix c; revision 2021-01-01; leaf v { type string; } }";
    let d =
        "module d { namespace urn:d; prefix d; import c { prefix c; revision-date 2020-01-01; } }";
    let dir = dir("other-revision", &[("c@2021-01-01.yang", c), ("d.yang", d)]);
    let mut files = SchemaSet::new();
    files.load_file(dir.join("d.yang")).unwrap();
    // a given text of another revision wins over a file of another revision too
    let mut s = given(&[c, d]);
    s.add_search_path(&dir);
    std::fs::write(dir.join("c@2022-01-01.yang"), c.replace("2021", "2022")).unwrap();
    s.load_module("d").unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(module(&files, "c").revision.as_deref(), Some("2021-01-01"));
    assert_eq!(module(&s, "c").revision.as_deref(), Some("2021-01-01"));
}

#[test]
fn a_module_that_fails_to_compile_is_not_marked_implemented() {
    let mut s = SchemaSet::new();
    // `q` reads, but its type is unknown, so the compile fails
    s.add_text("module q { namespace urn:q; prefix q; leaf v { type nothing; } }")
        .unwrap();
    assert!(s.load_module("q").is_err());
    s.add_text("module q { namespace urn:q; prefix q; leaf v { type string; } }")
        .unwrap();
    s.add_text("module r { namespace urn:r; prefix r; import q { prefix q; } }")
        .unwrap();
    s.load_module("r").unwrap();
    assert!(!module(&s, "q").implemented);
    assert!(module(&s, "r").implemented);
}

#[test]
fn a_deviation_in_a_submodule_is_listed_under_its_module() {
    let dev2 = "module dev2 { namespace urn:dev2; prefix e; include dev2-sub; }";
    let dev2_sub = "submodule dev2-sub {
  belongs-to dev2 { prefix e; }
  import a { prefix y; }
  deviation /y:top/y:y { deviate not-supported; }
}";
    let mut s = given(&[A, A_SUB, B, dev2, dev2_sub]);
    s.load_module("a").unwrap();
    s.load_module("dev2").unwrap();
    assert_eq!(module(&s, "a").deviations, vec!["dev2".to_owned()]);
    assert!(module(&s, "dev2").deviations.is_empty());
}
