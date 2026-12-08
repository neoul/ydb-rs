//! pyang-style tree output (RFC 8340 symbols).
//!
//! ```text
//! module: ietf-interfaces
//!   +--rw interfaces
//!      +--rw interface* [name]
//!         +--rw name           string
//!         +--rw enabled?       boolean
//! ```

use std::fmt::Write;

use super::{SKind, SNode, SchemaSet};

pub(crate) fn render(set: &SchemaSet) -> String {
    let mut out = String::new();
    for m in set.modules() {
        let roots: Vec<&SNode> = set.roots().iter().filter(|n| n.module == m.name).collect();
        let ops: Vec<&SNode> = set
            .operations()
            .iter()
            .filter(|n| n.module == m.name)
            .collect();
        if roots.is_empty() && ops.is_empty() {
            continue;
        }
        let _ = writeln!(out, "module: {}", m.name);
        nodes(&mut out, &roots, "  ", &[]);
        let rpcs: Vec<&SNode> = ops
            .iter()
            .copied()
            .filter(|n| matches!(n.kind, SKind::Rpc))
            .collect();
        let notifs: Vec<&SNode> = ops
            .iter()
            .copied()
            .filter(|n| matches!(n.kind, SKind::Notification))
            .collect();
        if !rpcs.is_empty() {
            let _ = writeln!(out, "\n  rpcs:");
            nodes(&mut out, &rpcs, "    ", &[]);
        }
        if !notifs.is_empty() {
            let _ = writeln!(out, "\n  notifications:");
            nodes(&mut out, &notifs, "    ", &[]);
        }
        out.push('\n');
    }
    out
}

fn nodes(out: &mut String, list: &[&SNode], prefix: &str, keys: &[String]) {
    let width = list
        .iter()
        .map(|n| label(n, keys).0.chars().count())
        .max()
        .unwrap_or(0);
    for (i, n) in list.iter().enumerate() {
        let last = i + 1 == list.len();
        let (name, ty) = label(n, keys);
        let flags = flags(n);
        let line = if ty.is_empty() {
            format!("{prefix}+--{flags} {name}")
        } else {
            format!("{prefix}+--{flags} {name:<width$}   {ty}")
        };
        let _ = writeln!(out, "{}", line.trim_end());
        let kids: Vec<&SNode> = n
            .children
            .iter()
            .filter(|c| !(matches!(c.kind, SKind::Input | SKind::Output) && c.children.is_empty()))
            .collect();
        if !kids.is_empty() {
            let p = format!("{prefix}{}  ", if last { " " } else { "|" });
            let k = match &n.kind {
                SKind::List { keys, .. } => keys.as_slice(),
                _ => &[],
            };
            nodes(out, &kids, &p, k);
        }
    }
}

fn flags(n: &SNode) -> &'static str {
    match n.kind {
        SKind::Rpc | SKind::Action => "-x",
        SKind::Notification => "-n",
        SKind::Input => "-w",
        SKind::Output => "ro",
        SKind::Choice { .. } | SKind::Case if n.config => "rw",
        _ if n.config => "rw",
        _ => "ro",
    }
}

/// Name with its RFC 8340 decorations, and the type column.
fn label(n: &SNode, keys: &[String]) -> (String, String) {
    let opt = |mandatory: bool| if mandatory { "" } else { "?" };
    match &n.kind {
        SKind::Container { presence } => (
            format!("{}{}", n.name, if *presence { "!" } else { "" }),
            String::new(),
        ),
        SKind::List { keys, .. } => {
            let k = if keys.is_empty() {
                String::new()
            } else {
                format!(" [{}]", keys.join(" "))
            };
            (format!("{}*{k}", n.name), String::new())
        }
        SKind::LeafList { ty, .. } => (format!("{}*", n.name), ty.display()),
        SKind::Leaf { ty, mandatory, .. } => (
            format!("{}{}", n.name, opt(*mandatory || keys.contains(&n.name))),
            ty.display(),
        ),
        SKind::Choice { mandatory, .. } => {
            (format!("({}){}", n.name, opt(*mandatory)), String::new())
        }
        SKind::Case => (format!(":({})", n.name), String::new()),
        SKind::Anydata => (format!("{}?", n.name), "<anydata>".into()),
        _ => (n.name.clone(), String::new()),
    }
}
