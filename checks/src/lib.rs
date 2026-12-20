//! Checks of the repository itself. The tests of the product are in `ydb/`.

pub mod stack;

use std::path::{Path, PathBuf};

/// The index of the documents, in `docs/`.
pub const INDEX: &str = "docs/README.md";

/// The broken document references of the repository at `root`, one line each:
///
/// - a relative link of a Markdown file that names no file,
/// - a document in `docs/` that the index does not link to,
/// - a `docs/...md` path in the source code of `ydb/` that names no file.
pub fn document_problems(root: &Path) -> Vec<String> {
    let docs = files(&root.join("docs"), "md", false);
    let mut markdown = files(root, "md", false);
    markdown.extend(docs.iter().cloned());
    markdown.push(root.join("docs/standards/README.md"));
    markdown.push(root.join("docs/yang/README.md"));
    let mut problems = Vec::new();
    for file in markdown.iter().filter(|f| f.is_file()) {
        let dir = file.parent().unwrap_or(root);
        for link in links(&read(file)) {
            if !dir.join(&link).exists() {
                problems.push(format!("{}: broken link `{link}`", shown(root, file)));
            }
        }
    }
    let indexed = links(&read(&root.join(INDEX)));
    for doc in &docs {
        let name = doc.file_name().unwrap_or_default().to_string_lossy();
        if name != "README.md" && !indexed.iter().any(|l| *l == name) {
            problems.push(format!("{INDEX}: `{name}` is not in the index"));
        }
    }
    for file in files(&root.join("ydb"), "rs", true) {
        for path in named_documents(&read(&file)) {
            if !root.join(&path).is_file() {
                problems.push(format!("{}: no document `{path}`", shown(root, &file)));
            }
        }
    }
    problems.sort();
    problems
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

/// The files with the extension `ext` in `dir`, and below it when `deep`.
fn files(dir: &Path, ext: &str, deep: bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if deep {
                out.extend(files(&path, ext, deep));
            }
        } else if path.extension().is_some_and(|e| e == ext) {
            out.push(path);
        }
    }
    out
}

/// The targets of the relative links, without their anchors. Code is not read.
fn links(markdown: &str) -> Vec<String> {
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
        // the parts between backticks are code
        for text in line.split('`').step_by(2) {
            for part in text.split("](").skip(1) {
                let target = part.split([')', '#', ' ']).next().unwrap_or("");
                if !target.is_empty() && !target.contains(':') {
                    out.push(target.to_owned());
                }
            }
        }
    }
    out
}

/// The `docs/...md` paths that a source file names.
fn named_documents(source: &str) -> Vec<String> {
    source
        .match_indices("docs/")
        .filter_map(|(i, _)| {
            let rest = &source[i..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || "/-_.".contains(c)))
                .unwrap_or(rest.len());
            let path = rest[..end].trim_end_matches('.');
            path.ends_with(".md").then(|| path.to_owned())
        })
        .collect()
}

/// The methods of the repository at `root` with a name of the form `x_of`, one line each:
/// `path:line: name`. AGENTS.md keeps that form for a free function. The directories `target`
/// and `node_modules`, and those that start with `.`, are not read.
pub fn x_of_methods(root: &Path) -> Vec<String> {
    let mut problems = Vec::new();
    for file in rust_files(root) {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for (i, line) in text.lines().enumerate() {
            if let Some(name) = x_of_method(line) {
                let at = file.strip_prefix(root).unwrap_or(&file).display();
                problems.push(format!(
                    "{at}:{}: the method `{name}` has the form `x_of`",
                    i + 1
                ));
            }
        }
    }
    problems.sort();
    problems
}

/// The name of the method that `line` declares, if the name has the form `x_of`. A method
/// has `self` as its first parameter.
pub fn x_of_method(line: &str) -> Option<&str> {
    let at = line.find("fn ")?;
    // a `fn` in a string is not a declaration
    if line[..at].contains('"') {
        return None;
    }
    let rest = &line[at + 3..];
    let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_'))?;
    let name = &rest[..end];
    if !name.ends_with("_of") || name == "_of" {
        return None;
    }
    let mut params = &rest[end..];
    if params.starts_with('<') {
        params = &params[params.find('>')? + 1..];
    }
    let first = params.strip_prefix('(')?.trim_start();
    let first = first.strip_prefix('&').unwrap_or(first);
    let first = match first.strip_prefix('\'') {
        Some(lifetime) => lifetime.split_once(' ')?.1,
        None => first,
    };
    let first = first.strip_prefix("mut ").unwrap_or(first);
    let is_self = first.starts_with("self")
        && !first[4..].starts_with(|c: char| c.is_alphanumeric() || c == '_');
    is_self.then_some(name)
}

/// The `.rs` files below `dir`, without `target`, `node_modules` and the hidden directories.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !(name == "target" || name == "node_modules" || name.starts_with('.')) {
                out.extend(rust_files(&path));
            }
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
    out
}
