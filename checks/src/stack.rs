//! Checks across the repositories of ydb-stack: the GitHub links between them, and the three
//! copies of `docs/introduction.ko.md`. The rules are in the ydb-stack document
//! `docs/documents-design.md`. This file is the same in ydb-stack, ydb-rs and ydb-netconf.

use std::path::{Path, PathBuf};

/// The repositories that a link can name.
pub const REPOSITORIES: [&str; 3] = ["ydb-stack", "ydb-rs", "ydb-netconf"];

const PREFIX: &str = "https://github.com/neoul/";
const INTRODUCTION: &str = "docs/introduction.ko.md";

/// A clone of ydb-stack with its submodules.
pub struct Stack {
    /// The directory of ydb-stack.
    pub root: PathBuf,
    /// The name and the directory of each repository, `ydb-stack` first. A submodule that is
    /// not initialized (its directory has no `.git`) is not in this list.
    pub repos: Vec<(String, PathBuf)>,
    /// The submodules that are not initialized.
    pub not_initialized: Vec<String>,
}

impl Stack {
    /// The stack that holds `repo_root`: `repo_root` is ydb-stack itself (it has a
    /// `.gitmodules`), or a submodule that the `.gitmodules` of its parent lists.
    pub fn find(repo_root: &Path) -> Option<Stack> {
        let repo_root = repo_root.canonicalize().ok()?;
        let root = if repo_root.join(".gitmodules").is_file() {
            repo_root.clone()
        } else {
            let parent = repo_root.parent()?;
            let name = repo_root.file_name()?.to_string_lossy().into_owned();
            if !submodule_paths(parent).contains(&name) {
                return None;
            }
            parent.to_path_buf()
        };
        let mut repos = vec![("ydb-stack".to_owned(), root.clone())];
        let mut not_initialized = Vec::new();
        for path in submodule_paths(&root) {
            let dir = root.join(&path);
            if dir.join(".git").exists() {
                repos.push((path, dir));
            } else {
                not_initialized.push(path);
            }
        }
        Some(Stack {
            root,
            repos,
            not_initialized,
        })
    }

    fn name_of(&self, repo_root: &Path) -> Option<&str> {
        let repo_root = repo_root.canonicalize().ok()?;
        self.repos
            .iter()
            .find(|(_, dir)| *dir == repo_root)
            .map(|(name, _)| name.as_str())
    }
}

/// The result of a check. `skipped` is true when the repository is not inside ydb-stack.
pub struct Report {
    /// One line for each problem, sorted.
    pub problems: Vec<String>,
    /// The check did not run.
    pub skipped: bool,
    /// The submodules that the check did not read, because they are not initialized.
    pub not_checked: Vec<String>,
}

impl Report {
    fn skipped() -> Report {
        Report {
            problems: Vec::new(),
            skipped: true,
            not_checked: Vec::new(),
        }
    }

    fn done(mut problems: Vec<String>, stack: &Stack) -> Report {
        problems.sort();
        Report {
            problems,
            skipped: false,
            not_checked: stack.not_initialized.clone(),
        }
    }
}

/// The bad GitHub links of the repository at `repo_root`:
///
/// - a link in its own Markdown files to its own repository (use a relative link). The
///   introduction is the exception, because its three copies are the same text,
/// - a link in its own Markdown files to a missing file of a different repository,
/// - a link in the Markdown files of a different repository to a missing file of this one.
pub fn url_problems(repo_root: &Path) -> Report {
    let Some(stack) = Stack::find(repo_root) else {
        return Report::skipped();
    };
    let Some(own) = stack.name_of(repo_root) else {
        return Report::skipped();
    };
    let mut problems = Vec::new();
    for (name, dir) in &stack.repos {
        for file in markdown_files(dir) {
            let shown = shown(dir, &file);
            for link in links(&read(&file)) {
                let Some(target) = stack.repos.iter().find(|r| r.0 == link.repo) else {
                    continue;
                };
                if name == own {
                    // The introduction is the same text in the three repositories, so it
                    // links to its own repository with GitHub links too.
                    if link.repo == own && shown != INTRODUCTION {
                        problems.push(format!(
                            "{shown}: link to own repository, use a relative path `{}`",
                            link.url
                        ));
                    } else if !target.1.join(&link.path).exists() {
                        problems.push(format!("{shown}: no file `{}`", link.url));
                    }
                } else if link.repo == own && !target.1.join(&link.path).exists() {
                    problems.push(format!("{name}/{shown}: no file `{}`", link.url));
                }
            }
        }
    }
    Report::done(problems, &stack)
}

/// The copies of `docs/introduction.ko.md` in the other repositories that differ from the
/// copy of the repository at `repo_root`, or that are missing.
pub fn introduction_problems(repo_root: &Path) -> Report {
    let Some(stack) = Stack::find(repo_root) else {
        return Report::skipped();
    };
    let Some(own) = stack.name_of(repo_root) else {
        return Report::skipped();
    };
    let Ok(mine) = std::fs::read(repo_root.join(INTRODUCTION)) else {
        return Report::done(vec![format!("{INTRODUCTION} is missing")], &stack);
    };
    let mut problems = Vec::new();
    for (name, dir) in stack.repos.iter().filter(|r| r.0 != own) {
        match std::fs::read(dir.join(INTRODUCTION)) {
            Err(_) => problems.push(format!("{INTRODUCTION}: {name}/{INTRODUCTION} is missing")),
            Ok(other) if other != mine => problems.push(format!(
                "{INTRODUCTION}: differs from {name}/{INTRODUCTION}"
            )),
            Ok(_) => {}
        }
    }
    Report::done(problems, &stack)
}

/// A link to a file of a repository of the stack.
struct Link {
    repo: String,
    path: String,
    url: String,
}

/// The links of the form `https://github.com/neoul/<repo>/(blob|tree)/main/<path>`, outside
/// fenced code blocks. The anchors are not read. A path with `<` is a pattern, not a link.
fn links(markdown: &str) -> Vec<Link> {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        for (start, _) in line.match_indices(PREFIX) {
            let rest = &line[start + PREFIX.len()..];
            let Some((repo, after)) = rest.split_once('/') else {
                continue;
            };
            if !REPOSITORIES.contains(&repo) {
                continue;
            }
            let Some(path) = after
                .strip_prefix("blob/main/")
                .or_else(|| after.strip_prefix("tree/main/"))
            else {
                continue;
            };
            let end = path
                .find(|c: char| c.is_whitespace() || ")]>`#\"'".contains(c))
                .unwrap_or(path.len());
            let path = path[..end].trim_end_matches(['.', ',', ';', ':']);
            // `<file>` and the like are patterns in the text, not links
            if path.contains('<') {
                continue;
            }
            let url_len = PREFIX.len() + repo.len() + 1 + "blob/main/".len() + path.len();
            out.push(Link {
                repo: repo.to_owned(),
                path: path.to_owned(),
                url: line[start..start + url_len].to_owned(),
            });
        }
    }
    out
}

/// The Markdown files that the checks read: the top-level ones, those of `docs/`, and
/// `docs/standards/README.md`.
fn markdown_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in [root.to_path_buf(), root.join("docs")] {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_file() && path.extension().is_some_and(|e| e == "md") {
                out.push(path);
            }
        }
    }
    let standards = root.join("docs/standards/README.md");
    if standards.is_file() {
        out.push(standards);
    }
    out
}

/// The `path` values of the `.gitmodules` in `root`, in their order.
fn submodule_paths(root: &Path) -> Vec<String> {
    read(&root.join(".gitmodules"))
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "path").then(|| value.trim().to_owned())
        })
        .collect()
}

fn read(file: &Path) -> String {
    std::fs::read_to_string(file).unwrap_or_default()
}

fn shown(root: &Path, file: &Path) -> String {
    file.strip_prefix(root)
        .unwrap_or(file)
        .display()
        .to_string()
}
