//! The documents of this repository: links, the index and the paths in the source code.

use std::path::{Path, PathBuf};

use repo_checks::document_problems;

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

#[test]
fn the_documents_of_the_repository_are_consistent() {
    let problems = document_problems(&root());
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
}

#[test]
fn the_links_to_the_other_repositories_are_good() {
    let report = repo_checks::stack::url_problems(&root());
    if report.skipped {
        eprintln!(
            "SKIPPED: not inside ydb-stack, the links to the other repositories are not checked"
        );
    }
    for name in &report.not_checked {
        eprintln!("NOT CHECKED: the submodule {name} is not initialized");
    }
    assert!(
        report.problems.is_empty(),
        "\n{}",
        report.problems.join("\n")
    );
}

#[test]
fn the_introduction_is_the_same_in_the_three_repositories() {
    let report = repo_checks::stack::introduction_problems(&root());
    if report.skipped {
        eprintln!("SKIPPED: not inside ydb-stack, the copies of the introduction are not compared");
    }
    for name in &report.not_checked {
        eprintln!("NOT CHECKED: the submodule {name} is not initialized");
    }
    assert!(
        report.problems.is_empty(),
        "\n{}",
        report.problems.join("\n")
    );
}

#[test]
fn the_copies_of_the_standards_are_the_same() {
    let report = repo_checks::stack::standard_problems(&root());
    if report.skipped {
        eprintln!("SKIPPED: not inside ydb-stack, the copies of the standards are not compared");
    }
    for name in &report.not_checked {
        eprintln!("NOT CHECKED: the submodule {name} is not initialized");
    }
    assert!(
        report.problems.is_empty(),
        "\n{}",
        report.problems.join("\n")
    );
}

struct Repo(PathBuf);

impl Repo {
    fn new(name: &str, files: &[(&str, &str)]) -> Repo {
        let root = std::env::temp_dir().join(format!("ydb-checks-{}-{name}", std::process::id()));
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Repo(root)
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn good_references_have_no_problem() {
    let repo = Repo::new(
        "good",
        &[
            ("README.md", "[d](docs/a.md#part) [w](https://x.org/y.md)\n"),
            ("docs/README.md", "[a](a.md)\n"),
            ("docs/a.md", "`[no](gone.md)`\n```\n[no](gone.md)\n```\n"),
            ("ydb/src/lib.rs", "// see docs/a.md.\n"),
        ],
    );
    assert_eq!(document_problems(&repo.0), Vec::<String>::new());
}

#[test]
fn each_broken_reference_is_reported() {
    let repo = Repo::new(
        "bad",
        &[
            ("README.md", "[d](docs/gone.md)\n"),
            ("docs/README.md", "no list\n"),
            ("docs/a.md", "text\n"),
            ("ydb/src/lib.rs", "// see docs/old.md\n"),
        ],
    );
    assert_eq!(
        document_problems(&repo.0),
        [
            "README.md: broken link `docs/gone.md`",
            "docs/README.md: `a.md` is not in the index",
            "ydb/src/lib.rs: no document `docs/old.md`",
        ]
    );
}

#[test]
fn a_broken_link_in_the_index_of_the_yang_modules_is_reported() {
    let repo = Repo::new(
        "yang-index",
        &[
            ("docs/README.md", "\n"),
            ("docs/yang/a@2020-01-01.yang", "module a;\n"),
            (
                "docs/yang/README.md",
                "[a](a@2020-01-01.yang) [g](gone.yang)\n",
            ),
        ],
    );
    assert_eq!(
        document_problems(&repo.0),
        ["docs/yang/README.md: broken link `gone.yang`"]
    );
}
