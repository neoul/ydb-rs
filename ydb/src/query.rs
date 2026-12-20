//! Evaluation of path expressions against a tree.

use crate::error::{Error, Result};
use crate::node::{Node, Value};
use crate::path::{Cond, Expr, Path, Seg, Step};
use crate::yang;

/// Every node matched by `expr`, in document order.
pub(crate) fn select<'a>(root: &'a Node, expr: &Expr) -> Vec<(Path, &'a Node)> {
    eval(vec![(Path::root(), root)], &expr.steps)
}

fn eval<'a>(mut cur: Vec<(Path, &'a Node)>, steps: &[Step]) -> Vec<(Path, &'a Node)> {
    for step in steps {
        let mut next = Vec::new();
        for (path, node) in cur {
            apply(step, path, node, &mut next);
        }
        cur = next;
        if cur.is_empty() {
            break;
        }
    }
    cur
}

fn apply<'a>(step: &Step, path: Path, node: &'a Node, out: &mut Vec<(Path, &'a Node)>) {
    match step {
        Step::Key(k) => match &node.value {
            Value::Seq(q) => {
                if let Some(c) = k
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| q.get(i).map(|c| (i, c)))
                {
                    out.push((path.join(Seg::Index(c.0)), c.1));
                }
            }
            _ => {
                if let Some(c) = node.get(k) {
                    let seg = match yang::list_keys(node) {
                        Some((_, keys, _)) => yang::entry_seg(&keys, k),
                        None => Seg::Key(k.clone()),
                    };
                    out.push((path.join(seg), c));
                }
            }
        },
        Step::Index(i) => match &node.value {
            Value::Seq(q) => {
                if let Some(idx) = resolve_index(*i, q.len()) {
                    out.push((path.join(Seg::Index(idx)), &q[idx]));
                }
            }
            _ if *i >= 0 => {
                let k = i.to_string();
                if let Some(c) = node.get(&k) {
                    out.push((path.join(Seg::Key(k)), c));
                }
            }
            _ => {}
        },
        Step::Any => {
            for (seg, c) in node.entries() {
                out.push((path.join(seg), c));
            }
        }
        Step::Keys(preds) => {
            // Direct lookup on a keyed list when every key has a value.
            if let Some((_, keys, _)) = yang::list_keys(node) {
                if preds.iter().all(|(k, v)| v.is_some() && keys.contains(k))
                    && preds.len() == keys.len()
                {
                    let kv: Vec<(String, String)> = preds
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone().unwrap()))
                        .collect();
                    if let Ok((internal, canon)) = yang::seg_entry_key(&keys, &Seg::Keys(kv)) {
                        if let Some(c) = node.get(&internal) {
                            out.push((path.join(Seg::Keys(canon)), c));
                        }
                    }
                    return;
                }
            }
            for (seg, c) in node.entries() {
                if matches_preds(c, preds) {
                    out.push((path.join(seg), c));
                }
            }
        }
        Step::Recurse => recurse(path, node, out),
        Step::Append => {}
        Step::Select(cond) => {
            if matches(node, cond) {
                out.push((path, node));
            }
        }
    }
}

fn recurse<'a>(path: Path, node: &'a Node, out: &mut Vec<(Path, &'a Node)>) {
    out.push((path.clone(), node));
    for (seg, c) in node.entries() {
        recurse(path.join(seg), c, out);
    }
}

/// `[k=v]` filter: every named field equals its value (`*` only requires
/// the field to exist; `.` is the node's own value).
fn matches_preds(n: &Node, preds: &[(String, Option<String>)]) -> bool {
    preds.iter().all(|(k, v)| {
        let got = if k == "." {
            n.as_str()
        } else {
            n.get(k).and_then(Node::as_str)
        };
        match v {
            Some(v) => got == Some(v.as_str()),
            None => got.is_some(),
        }
    })
}

fn matches(node: &Node, cond: &Cond) -> bool {
    let found = eval(vec![(Path::root(), node)], &cond.path)
        .iter()
        .any(|(_, n)| n.as_str() == Some(cond.value.as_str()));
    found != cond.negate
}

fn resolve_index(i: i64, len: usize) -> Option<usize> {
    let idx = if i < 0 { len as i64 + i } else { i };
    (idx >= 0 && (idx as usize) < len).then_some(idx as usize)
}

/// Turn an expression into the concrete paths a write should touch.
///
/// A concrete expression gives exactly one path, which may not exist yet
/// (`[+]` and an index equal to the sequence length append). Expressions with
/// wildcards or filters give the paths of the existing matches only.
pub(crate) fn resolve_for_write(root: &Node, expr: &Expr) -> Result<Vec<Path>> {
    let is_wild = |s: &Step| match s {
        Step::Any | Step::Recurse | Step::Select(_) => true,
        Step::Keys(kv) => kv.iter().any(|(_, v)| v.is_none()),
        _ => false,
    };
    if let Some(last_wild) = expr.steps.iter().rposition(is_wild) {
        // Existing matches of the wildcard part; the concrete rest of the
        // path is created under each of them (`.a[].x = 1` sets every `x`).
        if expr.steps[..=last_wild]
            .iter()
            .any(|s| matches!(s, Step::Append))
        {
            return Err(Error::InvalidPath(
                "`[+]` cannot come before wildcards or filters".into(),
            ));
        }
        let head = Expr {
            steps: expr.steps[..=last_wild].to_vec(),
        };
        let tail = &expr.steps[last_wild + 1..];
        return select(root, &head)
            .into_iter()
            .map(|(p, n)| resolve_from(Some(n), p, tail))
            .collect();
    }
    resolve_from(Some(root), Path::root(), &expr.steps).map(|p| vec![p])
}

/// Resolve concrete `steps` starting at `cur` (located at `path`).
fn resolve_from(cur: Option<&Node>, path: Path, steps: &[Step]) -> Result<Path> {
    let mut cur = cur;
    let mut path = path;
    for step in steps {
        let (seg, next) = match step {
            Step::Key(k) => match cur {
                Some(node) if node.is_seq() => {
                    let i: usize = k.parse().map_err(|_| {
                        Error::PathMismatch(format!("{path} is a sequence; `{k}` is not an index"))
                    })?;
                    (Seg::Index(i), node.get_index(i))
                }
                Some(node) => (Seg::Key(k.clone()), node.get(k)),
                None => (Seg::Key(k.clone()), None),
            },
            Step::Index(i) => match cur {
                Some(node) if node.is_mapping() => {
                    if *i < 0 {
                        return Err(Error::PathMismatch(format!(
                            "{path} is a mapping; negative index {i}"
                        )));
                    }
                    let k = i.to_string();
                    let c = node.get(&k);
                    (Seg::Key(k), c)
                }
                Some(node) => {
                    let len = node.len();
                    let idx = if *i < 0 {
                        resolve_index(*i, len).ok_or_else(|| {
                            Error::PathMismatch(format!("index {i} out of range at {path}"))
                        })?
                    } else {
                        *i as usize
                    };
                    (Seg::Index(idx), node.get_index(idx))
                }
                None if *i < 0 => {
                    return Err(Error::PathMismatch(format!(
                        "index {i} on missing sequence {path}"
                    )))
                }
                None => (Seg::Index(*i as usize), None),
            },
            Step::Keys(preds) => {
                let kv: Vec<(String, String)> = preds
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone().unwrap()))
                    .collect();
                let seg = Seg::Keys(kv.clone());
                match cur {
                    Some(node) if yang::list_keys(node).is_some() => {
                        let (_, keys, _) = yang::list_keys(node).unwrap();
                        let (internal, canon) = yang::seg_entry_key(&keys, &seg)?;
                        (Seg::Keys(canon), node.get(&internal))
                    }
                    // A plain sequence or mapping: an existing matching entry, or a new one.
                    Some(node) if node.is_branch() => {
                        match node.entries().find(|(_, c)| matches_preds(c, preds)) {
                            Some((s, c)) => (s, Some(c)),
                            None => (seg, None),
                        }
                    }
                    _ => (seg, None),
                }
            }
            Step::Append => {
                // Appends a new entry; later steps create inside it.
                match cur {
                    Some(c) if c.is_seq() || c.is_empty() || yang::list_keys(c).is_some() => {
                        (Seg::Index(c.len()), None)
                    }
                    Some(_) => {
                        return Err(Error::PathMismatch(format!(
                            "{path} is not a sequence; cannot append"
                        )))
                    }
                    None => (Seg::Index(0), None),
                }
            }
            _ => unreachable!("checked by is_concrete"),
        };
        path.push(seg);
        cur = next;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Node {
        Node::from_yaml(
            "ifs:\n  - name: eth0\n    mtu: 1500\n  - name: eth1\n    mtu: 9000\nsys:\n  host: a\n  sub:\n    host: b\n",
        )
        .unwrap()
    }

    fn q(n: &Node, e: &str) -> Vec<String> {
        select(n, &Expr::parse(e).unwrap())
            .into_iter()
            .map(|(p, _)| p.to_string())
            .collect()
    }

    #[test]
    fn queries() {
        let t = tree();
        assert_eq!(q(&t, ".ifs[].name"), vec![".ifs[0].name", ".ifs[1].name"]);
        assert_eq!(
            q(&t, ".ifs[] | select(.name == \"eth1\") | .mtu"),
            vec![".ifs[1].mtu"]
        );
        assert_eq!(
            q(&t, ".ifs[] | select(.name == \"eth1\").mtu"),
            vec![".ifs[1].mtu"]
        );
        assert_eq!(q(&t, ".ifs[] | select(.name != eth1)"), vec![".ifs[0]"]);
        assert_eq!(q(&t, "..host"), vec![".sys.host", ".sys.sub.host"]);
        assert_eq!(q(&t, ".sys.*"), vec![".sys.host", ".sys.sub"]);
        assert_eq!(q(&t, "/ifs/1/mtu"), vec![".ifs[1].mtu"]);
        assert_eq!(q(&t, ".ifs[-2].name"), vec![".ifs[0].name"]);
        assert!(q(&t, ".ifs[5]").is_empty());
    }

    #[test]
    fn key_predicates() {
        let t = Node::from_yaml(
            "if: !ydb!list:name\n  - {name: eth10, mtu: 1}\n  - {name: eth2, mtu: 2}\nr: !ydb!list:a;b\n  - {a: 1, b: x, v: p}\n  - {a: 1, b: y, v: q}\ndns: !ydb!leaf-list [1.1.1.1, 8.8.8.8]\nplain:\n  - {id: k, v: 1}\n",
        )
        .map(|mut n| {
            crate::yang::normalize(&mut n).unwrap();
            n
        })
        .unwrap();
        assert_eq!(q(&t, ".if[name=eth2].mtu"), vec![".if[name=eth2].mtu"]);
        assert_eq!(q(&t, "/if[name=eth10]/mtu"), vec![".if[name=eth10].mtu"]);
        assert_eq!(q(&t, ".if[]"), vec![".if[name=eth10]", ".if[name=eth2]"]); // byte order of the keys
        assert_eq!(
            q(&t, ".if[name=*].mtu"),
            vec![".if[name=eth10].mtu", ".if[name=eth2].mtu"]
        );
        assert_eq!(q(&t, ".r[b=y][a=1].v"), vec![".r[a=1][b=y].v"]); // keys in `key` order
        assert_eq!(q(&t, ".r[a=1]"), vec![".r[a=1][b=x]", ".r[a=1][b=y]"]); // partial key: filter
        assert_eq!(q(&t, ".dns[.=8.8.8.8]"), vec![".dns[1]"]);
        assert_eq!(q(&t, ".plain[id=k].v"), vec![".plain[0].v"]);
        assert_eq!(q(&t, "..mtu").len(), 2);
        assert!(q(&t, ".if[name=nope]").is_empty());
        assert_eq!(q(&t, "/if/eth2/mtu"), vec![".if[name=eth2].mtu"]); // libydb-style key segment
    }

    #[test]
    fn write_resolution() {
        let t = tree();
        let r = |e: &str| -> Vec<String> {
            resolve_for_write(&t, &Expr::parse(e).unwrap())
                .unwrap()
                .iter()
                .map(|p| p.to_string())
                .collect()
        };
        assert_eq!(r(".ifs[+]"), vec![".ifs[2]"]);
        assert_eq!(r("/ifs/+"), vec![".ifs[2]"]);
        assert_eq!(r(".ifs[-1].mtu"), vec![".ifs[1].mtu"]);
        assert_eq!(r(".new.list[0]"), vec![".new.list[0]"]);
        assert_eq!(r(".ifs[+].name"), vec![".ifs[2].name"]);
        assert_eq!(r(".ifs[].mtu"), vec![".ifs[0].mtu", ".ifs[1].mtu"]);
        assert_eq!(r(".ifs[].new.x"), vec![".ifs[0].new.x", ".ifs[1].new.x"]);
        assert_eq!(
            r(".ifs[] | select(.name == eth1) | .mtu"),
            vec![".ifs[1].mtu"]
        );
        assert!(resolve_for_write(&t, &Expr::parse("/ifs/x").unwrap()).is_err());
        assert!(resolve_for_write(&t, &Expr::parse(".sys[+]").unwrap()).is_err());
        assert!(resolve_for_write(&t, &Expr::parse(".ifs[+][]").unwrap()).is_err());
    }
}
