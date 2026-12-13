//! Checks of the repository itself. The tests of the product are in `ydb/`.

use std::path::{Path, PathBuf};

/// The index of the documents, in `docs/`.
pub const INDEX: &str = "docs/README.md";

/// The broken document references of the repository at `root`, one line each:
///
/// - a relative link of a Markdown file that names no file,
/// - a document in `docs/` that the index does not link to,
/// - a `docs/...md` path in the source code of `ydb/` that names no file,
/// - a Korean version `NAME.ko.md` whose headings do not match those of `NAME.md`.
pub fn document_problems(root: &Path) -> Vec<String> {
    let docs = files(&root.join("docs"), "md", false);
    let mut markdown = files(root, "md", false);
    markdown.extend(docs.iter().cloned());
    markdown.push(root.join("docs/standards/README.md"));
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
    for korean in &docs {
        let shown_name = shown(root, korean);
        let Some(base) = shown_name.strip_suffix(".ko.md") else {
            continue;
        };
        if headings(&read(korean)) != headings(&read(&root.join(format!("{base}.md")))) {
            problems.push(format!(
                "{shown_name}: the headings differ from `{base}.md`"
            ));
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

/// The level of each heading. Code is not read.
fn headings(markdown: &str) -> Vec<usize> {
    let mut fenced = false;
    let mut out = Vec::new();
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if !fenced && line.starts_with('#') {
            out.push(line.len() - line.trim_start_matches('#').len());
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
