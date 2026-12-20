//! Rules that depend on the YANG version of a module (RFC 7950 §1.1, §12).
//!
//! `check` walks the statement trees of all loaded sources and reports, as
//! `Conformance` warnings:
//!
//! * statements that exist only in YANG 1.1 but appear in a 1.0 source,
//! * names that YANG 1.0 forbids (`xml` prefix),
//! * `when` and `if-feature` on a list key in a 1.1 source (illegal in 1.1),
//! * module/submodule version mixes that §12 forbids.
//!
//! Escape and quote rules of strings (§6.1.3) and the character set (§6) are
//! not checked; they need the lexer.

use std::collections::BTreeMap;

use super::parse::{NoteKind, Stmt};
use super::{Source, Warning, WarningKind, YangVersion};

/// The version a source declares. A missing or unknown `yang-version` reads as 1.0
/// (an unknown value is reported by the compiler).
pub(crate) fn version_of(stmt: &Stmt) -> YangVersion {
    stmt.sub_arg("yang-version")
        .and_then(YangVersion::parse)
        .unwrap_or(YangVersion::V1)
}

/// Statements whose argument is an identifier (YANG 1.0 forbids an `xml` prefix): the
/// rules with `identifier-arg-str` and `prefix-arg-str` of RFC 6020 section 12. `module`
/// and `submodule` are the top statements: `check` checks them.
const NAMED: &[&str] = &[
    "import",
    "include",
    "belongs-to",
    "prefix",
    "argument",
    "bit",
    "container",
    "leaf",
    "leaf-list",
    "list",
    "choice",
    "case",
    "grouping",
    "typedef",
    "identity",
    "feature",
    "extension",
    "rpc",
    "notification",
    "anyxml",
];

pub(crate) fn check(sources: &BTreeMap<String, Source>) -> Vec<Warning> {
    let mut out = Vec::new();
    for (name, src) in sources {
        let v = version_of(&src.stmt);
        let mut w = Walker {
            module: name,
            version: v,
            out: &mut out,
        };
        if v == YangVersion::V1 {
            w.reserved(&src.stmt);
        }
        for s in &src.stmt.subs {
            w.walk(s, &src.stmt, &src.stmt);
        }
        if v == YangVersion::V11 {
            lexical(name, src, &mut out);
        }
        coexistence(name, src, v, sources, &mut out);
        revisions(name, src, sources, &mut out);
    }
    out
}

/// RFC 7950 §7.1.5, §7.1.6: an `import` or `include` with a `revision-date` wants that
/// revision. The set has one revision of each module (`sources` is keyed by name), so
/// another revision that is loaded is used. Report it.
fn revisions(name: &str, src: &Source, sources: &BTreeMap<String, Source>, out: &mut Vec<Warning>) {
    for (kw, verb) in [("import", "imports"), ("include", "includes")] {
        for s in src.stmt.subs_with(kw) {
            let (Some(want), Some(dep)) = (s.sub_arg("revision-date"), sources.get(s.arg())) else {
                continue;
            };
            let loaded = dep.stmt.subs_with("revision").map(Stmt::arg).max();
            if loaded == Some(want) {
                continue;
            }
            let used = match loaded {
                Some(r) => format!("revision {r} is loaded and used"),
                None => "the loaded module has no revision".to_owned(),
            };
            out.push(Warning {
                kind: WarningKind::RevisionNotLoaded,
                module: name.to_owned(),
                line: s.line,
                message: format!("`{name}` {verb} `{}` revision {want}, but {used}", s.arg()),
            });
        }
    }
}

struct Walker<'a> {
    module: &'a str,
    version: YangVersion,
    out: &'a mut Vec<Warning>,
}

impl Walker<'_> {
    fn add(&mut self, kind: WarningKind, line: usize, message: String) {
        self.out.push(Warning {
            kind,
            module: self.module.to_owned(),
            line,
            message,
        });
    }

    fn new_in_11(&mut self, s: &Stmt, what: &str) {
        self.add(
            WarningKind::Yang11InYang10,
            s.line,
            format!(
                "{what} is YANG 1.1, but this source is YANG 1.0 (declare `yang-version 1.1;`)"
            ),
        );
    }

    fn walk(&mut self, s: &Stmt, parent: &Stmt, root: &Stmt) {
        if self.version == YangVersion::V1 {
            self.v10_rules(s, parent);
        } else {
            self.v11_rules(s, root);
        }
        for c in &s.subs {
            self.walk(c, s, root);
        }
    }

    fn reserved(&mut self, s: &Stmt) {
        if has_xml_prefix(s.arg()) {
            self.add(
                WarningKind::ReservedName,
                s.line,
                format!(
                    "`{}` starts with `xml`; YANG 1.0 forbids this (YANG 1.1 allows it)",
                    s.arg()
                ),
            );
        }
    }

    fn v10_rules(&mut self, s: &Stmt, parent: &Stmt) {
        let p = parent.keyword.as_str();
        match s.keyword.as_str() {
            "action" => self.new_in_11(s, "`action`"),
            "anydata" => self.new_in_11(s, "`anydata`"),
            "notification" if !matches!(p, "module" | "submodule") => {
                self.new_in_11(s, "`notification` inside a data node")
            }
            "modifier" if p == "pattern" => self.new_in_11(s, "`modifier` in `pattern`"),
            "if-feature" => {
                if matches!(p, "bit" | "enum" | "identity" | "refine") {
                    self.new_in_11(s, &format!("`if-feature` in `{p}`"));
                } else if is_expression(s.arg()) {
                    self.new_in_11(s, "an `if-feature` expression");
                }
            }
            "identity" if s.subs_with("base").count() > 1 => {
                self.new_in_11(s, "an identity with several `base` statements")
            }
            "type" if s.subs_with("base").count() > 1 => {
                self.new_in_11(s, "an `identityref` with several `base` statements")
            }
            "must" if matches!(p, "input" | "output" | "notification") => {
                self.new_in_11(s, &format!("`must` in `{p}`"))
            }
            "require-instance" if p == "type" && is_leafref(parent.arg()) => {
                self.new_in_11(s, "`require-instance` in `leafref`")
            }
            "description" | "reference" if matches!(p, "import" | "include") => {
                self.new_in_11(s, &format!("`{}` in `{p}`", s.keyword))
            }
            "choice" if p == "choice" => self.new_in_11(s, "`choice` as a shorthand `case`"),
            "default" if p == "leaf-list" => self.new_in_11(s, "`default` in `leaf-list`"),
            _ => {}
        }
        if NAMED.contains(&s.keyword.as_str()) {
            self.reserved(s);
        }
    }

    /// RFC 7950 7.20.2 and 7.21.5: no `when` and no `if-feature` on a key leaf, and no
    /// `when` on the `uses` that brings a key leaf. RFC 7950 7.8.2: a key leaf is in the list
    /// or in a grouping that the list uses.
    fn v11_rules(&mut self, s: &Stmt, root: &Stmt) {
        if s.keyword != "list" {
            return;
        }
        let Some(key) = s.sub_arg("key") else { return };
        for k in key.split_whitespace() {
            let mut uses = Vec::new();
            let Some(l) = key_leaf(s, k, root, &mut uses, 0) else {
                continue;
            };
            let mut bad: Vec<(&str, &Stmt)> = ["when", "if-feature"]
                .into_iter()
                .filter_map(|kw| l.sub(kw).map(|b| (kw, b)))
                .collect();
            bad.extend(
                uses.iter()
                    .filter_map(|u| u.sub("when").map(|b| ("when", b))),
            );
            for (kw, b) in bad {
                self.add(
                    WarningKind::ConditionOnKey,
                    b.line,
                    format!(
                        "`{kw}` on key leaf `{k}` of list `{}` is illegal in YANG 1.1",
                        s.arg()
                    ),
                );
            }
        }
    }
}

/// The leaf `name` in `node` or in the groupings that it uses, and in `uses` the `uses`
/// statements on the way. Only groupings of this module are followed: one of another module
/// is not checked.
fn key_leaf<'s>(
    node: &'s Stmt,
    name: &str,
    root: &'s Stmt,
    uses: &mut Vec<&'s Stmt>,
    depth: usize,
) -> Option<&'s Stmt> {
    if let Some(l) = node.subs_with("leaf").find(|l| l.arg() == name) {
        return Some(l);
    }
    if depth > 32 {
        return None; // a loop of groupings: the compiler reports it
    }
    for u in node.subs_with("uses") {
        let Some(g) = grouping(root, u.arg()) else {
            continue;
        };
        uses.push(u);
        if let Some(l) = key_leaf(g, name, root, uses, depth + 1) {
            return Some(l);
        }
        uses.pop();
    }
    None
}

/// The grouping `name` of the module `root`, at any level. A name with a prefix other than
/// the prefix of the module is in another module.
fn grouping<'s>(root: &'s Stmt, name: &str) -> Option<&'s Stmt> {
    let name = match name.split_once(':') {
        Some((p, n)) if root.sub_arg("prefix") == Some(p) => n,
        Some(_) => return None,
        None => name,
    };
    fn find<'s>(s: &'s Stmt, name: &str) -> Option<&'s Stmt> {
        s.subs
            .iter()
            .find(|c| c.keyword == "grouping" && c.arg() == name)
            .or_else(|| s.subs.iter().find_map(|c| find(c, name)))
    }
    find(root, name)
}

/// RFC 7950 §6 and §6.1.3: what the lexer noted, reported for YANG 1.1 sources.
fn lexical(name: &str, src: &Source, out: &mut Vec<Warning>) {
    for n in &src.notes {
        let (kind, message) = match &n.kind {
            NoteKind::BadEscape(c) => (
                WarningKind::InvalidEscape,
                format!("`\\{c}` is not a legal escape in YANG 1.1 (only \\n, \\t, \\\" and \\\\)"),
            ),
            NoteKind::QuoteInUnquoted => (
                WarningKind::QuoteInUnquoted,
                "an unquoted string cannot contain a quote character in YANG 1.1".to_owned(),
            ),
            NoteKind::IllegalChar(c) => (
                WarningKind::IllegalCharacter,
                format!("U+{c:04X} is not a legal character in a YANG 1.1 module"),
            ),
        };
        out.push(Warning {
            kind,
            module: name.to_owned(),
            line: n.line,
            message,
        });
    }
}

/// RFC 7950 §12: no mixing of versions across include; a 1.0 source cannot
/// import a 1.1 module by revision.
fn coexistence(
    name: &str,
    src: &Source,
    v: YangVersion,
    sources: &BTreeMap<String, Source>,
    out: &mut Vec<Warning>,
) {
    let mut add = |kind, line, message| {
        out.push(Warning {
            kind,
            module: name.to_owned(),
            line,
            message,
        })
    };
    for inc in src.stmt.subs_with("include") {
        if let Some(sub) = sources.get(inc.arg()) {
            let sv = version_of(&sub.stmt);
            if sv != v {
                add(
                    WarningKind::MixedVersionInclude,
                    inc.line,
                    format!(
                        "`{name}` is YANG {} but includes `{}`, which is YANG {}",
                        label(v),
                        inc.arg(),
                        label(sv)
                    ),
                );
            }
        }
    }
    if v == YangVersion::V1 {
        for imp in src.stmt.subs_with("import") {
            if imp.sub("revision-date").is_none() {
                continue;
            }
            if let Some(m) = sources.get(imp.arg()) {
                if version_of(&m.stmt) == YangVersion::V11 {
                    add(
                        WarningKind::ImportOfNewerVersion,
                        imp.line,
                        format!(
                            "YANG 1.0 `{name}` imports the YANG 1.1 module `{}` by revision",
                            imp.arg()
                        ),
                    );
                }
            }
        }
    }
}

fn label(v: YangVersion) -> &'static str {
    match v {
        YangVersion::V1 => "1.0",
        YangVersion::V11 => "1.1",
    }
}

/// An `if-feature` argument that is more than one feature name.
fn is_expression(arg: &str) -> bool {
    arg.contains(['(', ')']) || arg.split_whitespace().count() > 1
}

fn is_leafref(type_name: &str) -> bool {
    type_name == "leafref" || type_name.ends_with(":leafref")
}

fn has_xml_prefix(name: &str) -> bool {
    name.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("xml"))
}
