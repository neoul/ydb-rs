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
    problems_of_signatures(root, |signature| {
        x_of_method(signature).map(|name| format!("the method `{name}` has the form `x_of`"))
    })
}

/// The functions of the repository at `root` with a name `is_x` or `has_x` that do other
/// work than an answer of yes or no, one line each: `path:line: problem`. AGENTS.md keeps
/// these names for a function that gives a `bool` and changes nothing.
pub fn misnamed_predicates(root: &Path) -> Vec<String> {
    problems_of_signatures(root, predicate_problem)
}

/// One line for each signature of the repository at `root` in which `problem` finds
/// something.
fn problems_of_signatures(root: &Path, problem: impl Fn(&str) -> Option<String>) -> Vec<String> {
    let mut problems = Vec::new();
    for file in rust_files(root) {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        for (line, signature) in signatures(&text) {
            if let Some(found) = problem(&signature) {
                let at = file.strip_prefix(root).unwrap_or(&file).display();
                problems.push(format!("{at}:{line}: {found}"));
            }
        }
    }
    problems.sort();
    problems
}

/// The declarations of functions in `text`: the number of the first line, and the text to
/// the `{` or the `;` as one line. A declaration can have its parameters on more lines.
pub fn signatures(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut lines = text.lines().enumerate();
    while let Some((i, line)) = lines.next() {
        if !declares_function(line) {
            continue;
        }
        let mut signature = line.trim().to_owned();
        while !has_end(&signature) {
            let Some((_, more)) = lines.next() else { break };
            signature.push(' ');
            signature.push_str(more.trim());
        }
        out.push((i + 1, signature));
    }
    out
}

/// If `signature` has the `{` of the body or the `;` of a declaration without a body. A `;`
/// in a type, as in `[u8; 32]`, is not the end.
fn has_end(signature: &str) -> bool {
    let mut depth = 0i32;
    for c in signature.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '{' | ';' if depth <= 0 => return true,
            _ => {}
        }
    }
    false
}

/// If `line` starts the declaration of a function.
fn declares_function(line: &str) -> bool {
    let line = line.trim_start();
    let Some(at) = line.find("fn ") else {
        return false;
    };
    let before = line[..at].split_whitespace();
    let mut before = before.filter(|w| !w.starts_with("pub"));
    let name = line[at + 3..].chars().next();
    before.all(|w| ["const", "async", "unsafe", "extern", "\"C\"", "default"].contains(&w))
        && name.is_some_and(|c| c.is_alphabetic() || c == '_')
}

/// What is wrong with the declaration `signature`, if its name is `is_x` or `has_x`: it
/// can change its object, or its result is not a `bool`. A question that can fail gives
/// `Result<bool>`.
pub fn predicate_problem(signature: &str) -> Option<String> {
    let rest = &signature[signature.find("fn ")? + 3..];
    let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_'))?;
    let name = &rest[..end];
    if !(name.starts_with("is_") || name.starts_with("has_")) {
        return None;
    }
    if rest.contains("&mut self") {
        return Some(format!(
            "`{name}` reads as a question, but it has `&mut self`"
        ));
    }
    // the result ends at the body, at the `;` or at the bounds of the types
    let result = rest.rsplit_once(") -> ").map(|(_, r)| r);
    let end = |r: &'_ str| r.find(['{', ';']).unwrap_or(r.len());
    let result = result.map(|r| r[..end(r)].split(" where ").next().unwrap_or(r).trim());
    // `Result<bool>`, `Result<bool, E>` and `io::Result<bool>` are questions that can fail
    let fallible = |r: &str| {
        let inner = r
            .rsplit("::")
            .next()
            .and_then(|r| r.strip_prefix("Result<bool"));
        inner.is_some_and(|rest| rest.starts_with('>') || rest.starts_with(','))
    };
    match result {
        Some("bool") => None,
        Some(r) if fallible(r) => None,
        Some(r) => Some(format!("`{name}` reads as a question, but it gives `{r}`")),
        None => Some(format!(
            "`{name}` reads as a question, but it gives nothing"
        )),
    }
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
