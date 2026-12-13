//! The documents of this repository: links, the index and the paths in the source code.

use std::path::{Path, PathBuf};

use repo_checks::document_problems;

#[test]
fn the_documents_of_the_repository_are_consistent() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let problems = document_problems(&root);
    assert!(problems.is_empty(), "\n{}", problems.join("\n"));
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
fn a_korean_version_has_the_headings_of_its_source() {
    let repo = Repo::new(
        "korean",
        &[
            (
                "docs/README.md",
                "[a](a.md) [k](a.ko.md) [b](b.md) [l](b.ko.md)\n",
            ),
            ("docs/a.md", "# A\n## One\n```\n# code\n```\n"),
            ("docs/a.ko.md", "# 가\n## 하나\n"),
            ("docs/b.md", "# B\n## One\n## Two\n"),
            ("docs/b.ko.md", "# 나\n## 하나\n"),
        ],
    );
    assert_eq!(
        document_problems(&repo.0),
        ["docs/b.ko.md: the headings differ from `docs/b.md`"]
    );
}
