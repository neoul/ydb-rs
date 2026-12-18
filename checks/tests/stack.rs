//! The links between the repositories of ydb-stack, and the copies of the introduction.

use std::path::PathBuf;

use repo_checks::stack::{introduction_problems, standard_problems, url_problems, Stack};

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

#[test]
fn a_url_in_a_tilde_or_long_fence_is_not_read() {
    let text = "~~~\nhttps://github.com/neoul/ydb-rs/blob/main/docs/gone1.md\n~~~\n\
                ````\n```\nhttps://github.com/neoul/ydb-rs/blob/main/docs/gone2.md\n```\n````\n\
                [after](https://github.com/neoul/ydb-rs/blob/main/docs/gone3.md)\n";
    let tree = Tree::stack("fences", &[("ydb-netconf/docs/a.md", text)]);
    assert_eq!(
        url_problems(&tree.join("ydb-netconf")).problems,
        ["docs/a.md: no file `https://github.com/neoul/ydb-rs/blob/main/docs/gone3.md`"]
    );
}

#[test]
fn a_query_and_a_percent_code_are_read_as_parts_of_a_url() {
    let good = "[q](https://github.com/neoul/ydb-rs/blob/main/docs/x.md?plain=1)\n\
                [s](https://github.com/neoul/ydb-rs/blob/main/docs/a%20b.md)\n";
    let bad = "[s](https://github.com/neoul/ydb-rs/blob/main/docs/c%20d.md?plain=1)\n";
    let tree = Tree::stack(
        "query",
        &[
            ("ydb-netconf/docs/good.md", good),
            ("ydb-netconf/docs/bad.md", bad),
            ("ydb-rs/docs/x.md", "x\n"),
            ("ydb-rs/docs/a b.md", "x\n"),
        ],
    );
    assert_eq!(
        url_problems(&tree.join("ydb-netconf")).problems,
        ["docs/bad.md: no file `https://github.com/neoul/ydb-rs/blob/main/docs/c%20d.md`"]
    );
}

#[test]
fn the_same_problem_is_reported_once() {
    let text = format!("[a]({RS_X}) and [b]({RS_X})\n[c]({RS_X})\n");
    let tree = Tree::stack("dup", &[("ydb-netconf/docs/a.md", &text)]);
    assert_eq!(
        url_problems(&tree.join("ydb-netconf")).problems,
        [format!("docs/a.md: no file `{RS_X}`")]
    );
}

#[test]
fn the_index_of_the_yang_modules_is_read() {
    let tree = Tree::stack(
        "yang",
        &[(
            "ydb-rs/docs/yang/README.md",
            "[p](https://github.com/neoul/ydb-netconf/blob/main/docs/gone.md)\n",
        )],
    );
    assert_eq!(
        url_problems(&tree.join("ydb-netconf")).problems,
        ["ydb-rs/docs/yang/README.md: no file `https://github.com/neoul/ydb-netconf/blob/main/docs/gone.md`"]
    );
}

#[test]
fn a_url_to_a_repository_outside_the_stack_is_not_read() {
    let tree = Tree::stack(
        "outside",
        &[(
            "ydb-netconf/docs/a.md",
            "[l](https://github.com/neoul/libydb/blob/main/docs/none.md)\n",
        )],
    );
    assert_eq!(
        url_problems(&tree.join("ydb-netconf")).problems,
        Vec::<String>::new()
    );
}

#[test]
fn a_url_from_the_root_to_the_root_is_reported() {
    let tree = Tree::stack(
        "root-own",
        &[(
            "docs/a.md",
            "[r](https://github.com/neoul/ydb-stack/blob/main/docs/README.md)\n",
        )],
    );
    assert_eq!(
        url_problems(&tree.0).problems,
        ["docs/a.md: link to own repository, use a relative path `https://github.com/neoul/ydb-stack/blob/main/docs/README.md`"]
    );
}

#[test]
fn a_directory_url_with_a_trailing_slash_is_good() {
    let tree = Tree::stack(
        "slash",
        &[(
            "ydb-netconf/docs/a.md",
            "[d](https://github.com/neoul/ydb-rs/tree/main/docs/)\n\
                 [g](https://github.com/neoul/ydb-rs/tree/main/gone/)\n",
        )],
    );
    assert_eq!(
        url_problems(&tree.join("ydb-netconf")).problems,
        ["docs/a.md: no file `https://github.com/neoul/ydb-rs/tree/main/gone/`"]
    );
}

#[test]
fn equal_copies_of_a_standard_have_no_problem() {
    let tree = Tree::stack(
        "std-good",
        &[
            ("ydb-rs/docs/standards/rfc1.txt", "RFC 1\n"),
            ("ydb-netconf/docs/standards/rfc1.txt", "RFC 1\n"),
            ("ydb-netconf/docs/standards/rfc2.txt", "only here\n"),
            ("ydb-rs/docs/yang/m@2020-01-01.yang", "module m;\n"),
            ("ydb-netconf/docs/yang/m@2020-01-01.yang", "module m;\n"),
            ("ydb-rs/docs/standards/README.md", "rows of ydb-rs\n"),
            (
                "ydb-netconf/docs/standards/README.md",
                "rows of ydb-netconf\n",
            ),
        ],
    );
    let report = standard_problems(&tree.join("ydb-netconf"));
    assert!(!report.skipped);
    assert_eq!(report.problems, Vec::<String>::new());
}

#[test]
fn a_different_copy_of_a_standard_is_reported() {
    let tree = Tree::stack(
        "std-bad",
        &[
            ("ydb-rs/docs/standards/rfc1.txt", "RFC 1\n"),
            ("ydb-netconf/docs/standards/rfc1.txt", "RFC 1, changed\n"),
            ("docs/yang/m@2020-01-01.yang", "module m;\n"),
            ("ydb-netconf/docs/yang/m@2020-01-01.yang", "module m { }\n"),
        ],
    );
    assert_eq!(
        standard_problems(&tree.join("ydb-netconf")).problems,
        [
            "docs/standards/rfc1.txt: differs from ydb-rs/docs/standards/rfc1.txt",
            "docs/yang/m@2020-01-01.yang: differs from ydb-stack/docs/yang/m@2020-01-01.yang",
        ]
    );
}

#[test]
fn alone_the_copies_of_the_standards_are_not_compared() {
    let tree = Tree::new("std-alone", &[("docs/standards/rfc1.txt", "RFC 1\n")]);
    assert!(standard_problems(&tree.0).skipped);
}
