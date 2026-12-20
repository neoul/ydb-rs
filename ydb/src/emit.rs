//! YAML output.

use std::fmt::Write;

use crate::node::{Node, Value};
use crate::yang;

/// Render `node` as a block-style YAML document.
pub(crate) fn to_yaml(node: &Node) -> String {
    let mut out = String::new();
    if has_ydb_tag(node) {
        // Declare the handle so that any YAML tool accepts the output.
        let _ = write!(out, "%TAG !ydb! {}\n---\n", crate::yaml::YDB_PREFIX);
    }
    match &node.value {
        Value::Scalar(_) => {
            out.push_str(&inline(node));
            out.push('\n');
        }
        _ if node.is_empty() => {
            out.push_str(&inline(node));
            out.push('\n');
        }
        _ => {
            if let Some(t) = node.tag.as_deref().filter(|t| *t != "!!set") {
                out.push_str(t);
                out.push('\n');
            } else if matches!(node.value, Value::OMap(_)) {
                out.push_str("!!omap\n");
            }
            block(&mut out, node, 0);
        }
    }
    out
}

fn has_ydb_tag(n: &Node) -> bool {
    n.tag.as_deref().is_some_and(|t| t.starts_with("!ydb!"))
        || n.children().any(|(_, c)| has_ydb_tag(c))
}

/// Children of a non-empty container, one per line at `indent`.
fn block(out: &mut String, node: &Node, indent: usize) {
    let pad = " ".repeat(indent);
    if let Some((_, keys, _)) = yang::list_keys(node) {
        // A YANG list is written as a sequence of entries, key leaves first.
        for (_, e) in node.children() {
            let _ = write!(out, "{pad}- ");
            let mut first = true;
            let ordered = keys
                .iter()
                .filter_map(|k| e.get(k).map(|v| (k.as_str(), v)))
                .chain(e.children().filter_map(|(k, v)| match k {
                    crate::node::Key::Name(n) if !keys.iter().any(|x| x == n) => Some((n, v)),
                    _ => None,
                }));
            for (k, v) in ordered {
                let p = if first {
                    String::new()
                } else {
                    " ".repeat(indent + 2)
                };
                first = false;
                entry(out, &p, &key(k), v, indent + 2);
            }
            if first {
                out.push_str("{}\n");
            }
        }
        return;
    }
    let is_set = node.tag.as_deref() == Some("!!set");
    match &node.value {
        Value::Scalar(_) => unreachable!(),
        Value::Map(m) => {
            for (k, v) in m {
                if is_set && v.is_scalar() && v.is_empty() && v.tag.is_none() {
                    let _ = writeln!(out, "{pad}? {}", key(k));
                } else {
                    entry(out, &pad, &key(k), v, indent);
                }
            }
        }
        Value::OMap(m) => {
            for (k, v) in m {
                let _ = write!(out, "{pad}- ");
                entry(out, "", &key(k), v, indent + 2);
            }
        }
        Value::Seq(q) => {
            for v in q {
                if v.is_branch()
                    && !v.is_empty()
                    && v.tag.is_none()
                    && matches!(v.value, Value::Map(_))
                {
                    // `- key: value` with the remaining keys aligned under the first.
                    let _ = write!(out, "{pad}- ");
                    let mut first = true;
                    if let Value::Map(m) = &v.value {
                        for (k, c) in m {
                            let p = if first {
                                String::new()
                            } else {
                                " ".repeat(indent + 2)
                            };
                            first = false;
                            entry(out, &p, &key(k), c, indent + 2);
                        }
                    }
                } else if v.is_branch() && !v.is_empty() {
                    let _ = writeln!(out, "{pad}-{}", header(v));
                    block(out, v, indent + 2);
                } else {
                    let s = inline(v);
                    if s.is_empty() {
                        let _ = writeln!(out, "{pad}-");
                    } else {
                        let _ = writeln!(out, "{pad}- {s}");
                    }
                }
            }
        }
    }
}

/// `key: value` or `key:` followed by an indented block.
fn entry(out: &mut String, pad: &str, k: &str, v: &Node, indent: usize) {
    if v.is_branch() && !v.is_empty() {
        let _ = writeln!(out, "{pad}{k}:{}", header(v));
        block(out, v, indent + 2);
    } else {
        let s = inline(v);
        if s.is_empty() {
            let _ = writeln!(out, "{pad}{k}:");
        } else {
            let _ = writeln!(out, "{pad}{k}: {s}");
        }
    }
}

/// Tag shown after `key:` for a non-empty container.
fn header(v: &Node) -> String {
    match (&v.tag, &v.value) {
        (Some(t), _) => format!(" {t}"),
        (None, Value::OMap(_)) => " !!omap".into(),
        _ => String::new(),
    }
}

/// A scalar or an empty container on one line (without the trailing newline).
fn inline(v: &Node) -> String {
    let body = match &v.value {
        _ if yang::list_keys(v).is_some() => "[]".into(),
        Value::Scalar(s) => scalar(s),
        Value::Map(_) | Value::OMap(_) => "{}".into(),
        Value::Seq(_) => "[]".into(),
    };
    let tag = match (&v.tag, &v.value) {
        (Some(t), _) => Some(t.as_str()),
        (None, Value::OMap(_)) => Some("!!omap"),
        _ => None,
    };
    match tag {
        Some(t) if body.is_empty() => t.to_owned(),
        Some(t) => format!("{t} {body}"),
        None => body,
    }
}

fn key(k: &str) -> String {
    if k.is_empty() {
        "\"\"".into()
    } else {
        scalar(k)
    }
}

/// A scalar, double-quoted only when plain style would change its meaning.
pub(crate) fn scalar(s: &str) -> String {
    if s.is_empty() {
        return String::new();
    }
    if needs_quotes(s) {
        quote(s)
    } else {
        s.to_owned()
    }
}

fn needs_quotes(s: &str) -> bool {
    let first = s.chars().next().unwrap();
    if "-?:,[]{}#&*!|>'\"%@`".contains(first) {
        // `-1`, `-x` and similar are fine unless followed by a space or alone.
        let plain_dash = first == '-' && s.len() > 1 && !s[1..].starts_with(' ');
        if !plain_dash {
            return true;
        }
    }
    s == "~"
        || s.starts_with(' ')
        || s.ends_with(' ')
        || s.ends_with(':')
        || s.contains(": ")
        || s.contains(" #")
        || s.chars().any(|c| c.is_control())
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use crate::node::Node;

    fn round_trip(src: &str) -> String {
        let n = Node::from_yaml(src).unwrap();
        let out = n.to_yaml();
        let back = Node::from_yaml(&out).unwrap();
        assert_eq!(n, back, "round trip failed:\n{out}");
        out
    }

    #[test]
    fn layout() {
        let out = round_trip(
            "b: 2\na:\n  list:\n    - x\n    - k: 1\n      j: 2\n    - [1, 2]\n  e: {}\n",
        );
        assert_eq!(
            out,
            "a:\n  e: {}\n  list:\n    - x\n    - j: 2\n      k: 1\n    -\n      - 1\n      - 2\nb: 2\n"
        );
    }

    #[test]
    fn quoting_and_tags() {
        let out = round_trip(
            "a: \"x: y\"\nb: \"- z\"\nc: \" pad\"\nd: \"line\\nbreak\"\ne: !!str 123\nf: -1\ng: \"~\"\nh:\n\"\": empty key\n",
        );
        assert!(out.contains("a: \"x: y\"\n"));
        assert!(out.contains("e: !!str 123\n"));
        assert!(out.contains("f: -1\n"));
        assert!(out.contains("h:\n"));
    }

    #[test]
    fn yang_list() {
        let mut n = Node::from_yaml(
            "if: !ydb!list:name\n  - {mtu: 1, name: eth10}\n  - {name: eth2}\ne: !ydb!list:k []\n",
        )
        .unwrap();
        crate::yang::normalize(&mut n).unwrap();
        let out = n.to_yaml();
        assert!(out.starts_with("%TAG !ydb! "));
        assert!(out.ends_with("e: !ydb!list:k []\nif: !ydb!list:name\n  - name: eth10\n    mtu: 1\n  - name: eth2\n"), "{out}");
        let mut back = Node::from_yaml(&out).unwrap();
        crate::yang::normalize(&mut back).unwrap();
        assert_eq!(back, n);
    }

    #[test]
    fn omap_set() {
        let out = round_trip("o: !!omap\n  - z: 1\n  - a:\n      n: 1\ns: !!set\n  ? q\n  ? p\n");
        assert_eq!(
            out,
            "o: !!omap\n  - z: 1\n  - a:\n      n: 1\ns: !!set\n  ? p\n  ? q\n"
        );
    }
}
