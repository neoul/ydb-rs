//! The links between the repositories of ydb-stack, and the copies of the introduction.

use std::path::PathBuf;

use repo_checks::stack::{introduction_problems, url_problems, Stack};

struct Tree(PathBuf);

impl Tree {
    fn new(name: &str, files: &[(&str, &str)]) -> Tree {
        let root = std::env::temp_dir().join(format!("stack-checks-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for (path, text) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Tree(root)
    }

    /// A stack with the two submodules, and the files given.
    fn stack(name: &str, files: &[(&str, &str)]) -> Tree {
        let mut all = vec![
            (
                ".gitmodules",
                "[submodule \"ydb-rs\"]\n\tpath = ydb-rs\n\turl = ../ydb-rs.git\n\
                 [submodule \"ydb-netconf\"]\n\tpath = ydb-netconf\n\turl = ../ydb-netconf.git\n",
            ),
            ("docs/README.md", "\n"),
            ("ydb-rs/.git", "gitdir: ../.git/modules/ydb-rs\n"),
            ("ydb-rs/docs/README.md", "\n"),
            ("ydb-netconf/.git", "gitdir: ../.git/modules/ydb-netconf\n"),
            ("ydb-netconf/docs/README.md", "\n"),
        ];
        all.extend_from_slice(files);
        Tree::new(name, &all)
    }

    fn join(&self, path: &str) -> PathBuf {
        self.0.join(path)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const RS_X: &str = "https://github.com/neoul/ydb-rs/blob/main/docs/x.md";

#[test]
fn alone_the_url_and_copy_checks_are_skipped() {
    let tree = Tree::new("alone", &[("docs/a.md", &format!("[x]({RS_X})\n"))]);
    let urls = url_problems(&tree.0);
    assert!(urls.skipped);
    assert!(urls.problems.is_empty());
    assert!(introduction_problems(&tree.0).skipped);
}

#[test]
fn the_root_of_the_stack_finds_its_submodules() {
    let tree = Tree::stack("find", &[]);
    for start in [
        tree.0.clone(),
        tree.join("ydb-rs"),
        tree.join("ydb-netconf"),
    ] {
        let stack = Stack::find(&start).unwrap();
        let names: Vec<&str> = stack.repos.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(names, ["ydb-stack", "ydb-rs", "ydb-netconf"]);
    }
    assert!(Stack::find(&tree.join("docs")).is_none());
}

#[test]
fn good_urls_have_no_problem() {
    let text = format!(
        "[x]({RS_X}#part) and <https://github.com/neoul/ydb-stack/tree/main/docs>.\n\
         `https://github.com/neoul/<repository>/blob/main/<path>` is the form.\n\
         `https://github.com/neoul/ydb-rs/blob/main/docs/<file>` is a pattern too.\n"
    );
    let tree = Tree::stack(
        "good",
        &[
            ("ydb-netconf/docs/a.md", &text),
            ("ydb-rs/docs/x.md", "x\n"),
        ],
    );
    let report = url_problems(&tree.join("ydb-netconf"));
    assert!(!report.skipped);
    assert_eq!(report.problems, Vec::<String>::new());
}

#[test]
fn each_bad_url_is_reported() {
    let text = "[g](https://github.com/neoul/ydb-rs/blob/main/docs/gone.md)\n\
                [own](https://github.com/neoul/ydb-netconf/blob/main/docs/a.md)\n\
                ```\nhttps://github.com/neoul/ydb-rs/blob/main/docs/gone2.md\n```\n";
    let tree = Tree::stack(
        "bad",
        &[
            ("ydb-netconf/docs/a.md", text),
            (
                "ydb-rs/docs/b.md",
                "[m](https://github.com/neoul/ydb-netconf/blob/main/docs/missing.md)\n",
            ),
        ],
    );
    assert_eq!(
        url_problems(&tree.join("ydb-netconf")).problems,
        [
            "docs/a.md: link to own repository, use a relative path `https://github.com/neoul/ydb-netconf/blob/main/docs/a.md`",
            "docs/a.md: no file `https://github.com/neoul/ydb-rs/blob/main/docs/gone.md`",
            "ydb-rs/docs/b.md: no file `https://github.com/neoul/ydb-netconf/blob/main/docs/missing.md`",
        ]
    );
}

#[test]
fn equal_introductions_have_no_problem() {
    let tree = Tree::stack(
        "intro-good",
        &[
            ("docs/introduction.ko.md", "소개\n"),
            ("ydb-rs/docs/introduction.ko.md", "소개\n"),
            ("ydb-netconf/docs/introduction.ko.md", "소개\n"),
        ],
    );
    let report = introduction_problems(&tree.join("ydb-netconf"));
    assert!(!report.skipped);
    assert_eq!(report.problems, Vec::<String>::new());
}

#[test]
fn a_different_or_missing_introduction_is_reported() {
    let tree = Tree::stack(
        "intro-bad",
        &[
            ("ydb-rs/docs/introduction.ko.md", "옛 소개\n"),
            ("ydb-netconf/docs/introduction.ko.md", "소개\n"),
        ],
    );
    assert_eq!(
        introduction_problems(&tree.join("ydb-netconf")).problems,
        [
            "docs/introduction.ko.md: differs from ydb-rs/docs/introduction.ko.md",
            "docs/introduction.ko.md: ydb-stack/docs/introduction.ko.md is missing",
        ]
    );
}

#[test]
fn the_introduction_may_link_to_its_own_repository() {
    // The three copies are the same text, so their links are GitHub links everywhere.
    let tree = Tree::stack(
        "intro-own",
        &[(
            "ydb-netconf/docs/introduction.ko.md",
            "[r](https://github.com/neoul/ydb-netconf/blob/main/docs/README.md)\n\
             [g](https://github.com/neoul/ydb-netconf/blob/main/docs/gone.md)\n",
        )],
    );
    assert_eq!(
        url_problems(&tree.join("ydb-netconf")).problems,
        ["docs/introduction.ko.md: no file `https://github.com/neoul/ydb-netconf/blob/main/docs/gone.md`"]
    );
}

#[test]
fn a_submodule_that_is_not_initialized_is_not_checked() {
    // ydb-rs is an empty directory: `git submodule update --init` did not run for it.
    let tree = Tree::new(
        "no-init",
        &[
            (".gitmodules", "[submodule \"ydb-rs\"]\n\tpath = ydb-rs\n[submodule \"ydb-netconf\"]\n\tpath = ydb-netconf\n"),
            ("docs/introduction.ko.md", "소개\n"),
            ("ydb-netconf/.git", "gitdir: ../.git/modules/ydb-netconf\n"),
            ("ydb-netconf/docs/introduction.ko.md", "소개\n"),
            (
                "ydb-netconf/docs/a.md",
                "[x](https://github.com/neoul/ydb-rs/blob/main/docs/x.md)\n",
            ),
        ],
    );
    std::fs::create_dir_all(tree.join("ydb-rs")).unwrap();
    let urls = url_problems(&tree.join("ydb-netconf"));
    assert_eq!(urls.problems, Vec::<String>::new());
    assert_eq!(urls.not_checked, ["ydb-rs"]);
    let intro = introduction_problems(&tree.join("ydb-netconf"));
    assert_eq!(intro.problems, Vec::<String>::new());
    assert_eq!(intro.not_checked, ["ydb-rs"]);
}
