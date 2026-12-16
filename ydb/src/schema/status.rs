//! RFC 7950 §7.21.2: a `current` definition does not reference a `deprecated` or
//! `obsolete` definition of the same module, and a `deprecated` definition does not
//! reference an `obsolete` one. The references checked are `type` (typedef), `uses`
//! (grouping), `base` (identity) and `if-feature` (feature).
//!
//! A definition without a `status` has the status of the nearest definition around it
//! that has one, or `current`. RFC 7950 gives `current` as the default. ydb-rs takes
//! the status of the parent, so that the nodes inside a deprecated container are not
//! all reported.

use std::collections::{BTreeMap, HashMap};

use super::parse::Stmt;
use super::{Source, Status, Warning, WarningKind};

/// The kinds of definition that a reference can name, with the keyword that
/// references each one.
const KINDS: &[(&str, &str)] = &[
    ("typedef", "type"),
    ("grouping", "uses"),
    ("identity", "base"),
    ("feature", "if-feature"),
];

pub(crate) fn check(sources: &BTreeMap<String, Source>) -> Vec<Warning> {
    // A submodule is a part of the module it belongs to.
    let owner = |name: &str, src: &Source| -> String {
        if src.stmt.keyword == "submodule" {
            src.stmt.sub_arg("belongs-to").unwrap_or(name).to_owned()
        } else {
            name.to_owned()
        }
    };
    // (module, kind, name) → status. A name defined twice with two statuses (in two
    // scopes) is left out, so it is not reported.
    let mut defs: HashMap<(String, &str, String), Option<Status>> = HashMap::new();
    for (name, src) in sources {
        let module = owner(name, src);
        collect(&src.stmt, &module, &mut defs);
    }
    let mut out = Vec::new();
    for (name, src) in sources {
        let module = owner(name, src);
        let prefix = match src.stmt.keyword.as_str() {
            "submodule" => src.stmt.sub("belongs-to").and_then(|b| b.sub_arg("prefix")),
            _ => src.stmt.sub_arg("prefix"),
        }
        .unwrap_or("");
        let cx = Walk {
            source: name,
            module: &module,
            prefix,
            defs: &defs,
        };
        for s in &src.stmt.subs {
            cx.walk(s, Status::Current, &mut out);
        }
    }
    out
}

fn collect(s: &Stmt, module: &str, defs: &mut HashMap<(String, &str, String), Option<Status>>) {
    for c in &s.subs {
        if let Some(&(kind, _)) = KINDS.iter().find(|(k, _)| *k == c.keyword) {
            let status = Status::parse(c.sub_arg("status").unwrap_or("current"));
            let key = (module.to_owned(), kind, c.arg().to_owned());
            defs.entry(key)
                .and_modify(|v| {
                    if *v != Some(status) {
                        *v = None
                    }
                })
                .or_insert(Some(status));
        }
        collect(c, module, defs);
    }
}

struct Walk<'a> {
    source: &'a str,
    module: &'a str,
    prefix: &'a str,
    defs: &'a HashMap<(String, &'static str, String), Option<Status>>,
}

impl Walk<'_> {
    fn walk(&self, s: &Stmt, around: Status, out: &mut Vec<Warning>) {
        let status = s.sub_arg("status").map(Status::parse).unwrap_or(around);
        if let Some(&(kind, _)) = KINDS.iter().find(|(_, r)| *r == s.keyword) {
            let names: Vec<&str> = if kind == "feature" {
                s.arg()
                    .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
                    .filter(|w| !w.is_empty() && !matches!(*w, "not" | "and" | "or"))
                    .collect()
            } else {
                vec![s.arg()]
            };
            for n in names {
                self.reference(s, kind, n, around, out);
            }
        }
        for c in &s.subs {
            if c.keyword != "status" {
                self.walk(c, status, out);
            }
        }
    }

    /// `s` (in a definition of status `from`) names the `kind` `name`.
    fn reference(&self, s: &Stmt, kind: &str, name: &str, from: Status, out: &mut Vec<Warning>) {
        let local = match name.split_once(':') {
            Some((p, l)) if p == self.prefix => l,
            Some(_) => return, // another module
            None => name,
        };
        let key = (self.module.to_owned(), kind, local.to_owned());
        let Some(Some(to)) = self.defs.get(&key) else {
            return; // a built-in type, or a name defined twice
        };
        if *to > from {
            out.push(Warning {
                kind: WarningKind::StatusReference,
                module: self.source.to_owned(),
                line: s.line,
                message: format!(
                    "a {} definition references the {} {kind} `{local}` (RFC 7950 §7.21.2)",
                    from.as_str(),
                    to.as_str()
                ),
            });
        }
    }
}
