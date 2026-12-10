//! A schema attached at a path (docs/yang-datastore-design.md, phase 1).
//!
//! `Ydb::attach("/devices/device[name=*]/config", schema)` makes everything at
//! and below those nodes follow `schema`, as if that subtree were a data tree
//! of its own: paths, types and constraints are relative to the mount point, and
//! the schema sees nothing outside it (RFC 8528 §3.1 "mount jail"; the data is
//! the subtree, so `/` in an XPath expression is the mount point). The same
//! `Arc<SchemaSet>` can be attached at several paths.
//!
//! A `*` as the value of a list key in the pattern matches every entry.

use std::sync::Arc;

use crate::error::{Error, Result};
use crate::node::{Node, Value};
use crate::path::{Path, Seg};
use crate::schema::SchemaSet;
use crate::yang::Schema;

/// The value in a pattern that matches any list key value.
pub(crate) const ANY: &str = "*";

#[derive(Clone)]
pub(crate) struct Mount {
    pub at: Path,
    pub schema: Arc<SchemaSet>,
}

/// Does the pattern segment `pat` match the concrete segment `got`?
fn seg_match(pat: &Seg, got: &Seg) -> bool {
    match (pat, got) {
        (Seg::Key(a), Seg::Key(b)) => a == b,
        (Seg::Keys(p), Seg::Keys(g)) => {
            p.len() == g.len()
                && p.iter()
                    .all(|(k, v)| g.iter().any(|(gk, gv)| gk == k && (v == ANY || v == gv)))
        }
        // `/list/eth0`: the internal key of a single-key list.
        (Seg::Keys(p), Seg::Key(g)) => p.len() == 1 && (p[0].1 == ANY || p[0].1 == *g),
        _ => false,
    }
}

/// Parse an attach pattern. `Path::parse` takes concrete paths only, so the
/// `*` of `[key=*]` is carried through it as a placeholder value.
pub(crate) fn parse_pattern(s: &str) -> Result<Path> {
    const HOLD: &str = "\u{1}any\u{1}";
    let p = Path::parse(&s.replace("=*]", &format!("={HOLD}]")))?;
    Ok(Path::from_segments(p.segments().iter().map(|seg| {
        match seg {
            Seg::Keys(kv) => Seg::Keys(
                kv.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            if v == HOLD { ANY.to_owned() } else { v.clone() },
                        )
                    })
                    .collect(),
            ),
            other => other.clone(),
        }
    })))
}

impl Mount {
    /// Check a pattern: names and list keys only, ending at a node (not at a
    /// list entry), not the root.
    pub fn new(at: Path, schema: Arc<SchemaSet>) -> Result<Mount> {
        let segs = at.segments();
        let bad = |why: &str| Err(Error::InvalidPath(format!("attach `{at}`: {why}")));
        match segs.last() {
            None => return bad("use set_schema or load_yang for the root"),
            Some(Seg::Key(_)) => {}
            Some(_) => return bad("the last segment must name a node, not a list entry"),
        }
        if segs.iter().any(|s| matches!(s, Seg::Index(_))) {
            return bad("an index cannot be part of a pattern");
        }
        Ok(Mount { at, schema })
    }

    /// The path relative to the mount point, if `p` is at or below it.
    pub fn rel(&self, p: &Path) -> Option<Path> {
        let (a, s) = (self.at.segments(), p.segments());
        (s.len() >= a.len() && a.iter().zip(s).all(|(x, y)| seg_match(x, y)))
            .then(|| Path::from_segments(s[a.len()..].iter().cloned()))
    }

    /// The rest of the pattern, if the mount point is strictly below `p`.
    pub fn below(&self, p: &Path) -> Option<&[Seg]> {
        let (a, s) = (self.at.segments(), p.segments());
        (a.len() > s.len() && s.iter().zip(a).all(|(y, x)| seg_match(x, y))).then(|| &a[s.len()..])
    }

    /// Can one path be matched by both patterns, or is one above the other?
    pub fn overlaps(&self, o: &Mount) -> bool {
        self.at
            .segments()
            .iter()
            .zip(o.at.segments())
            .all(|(x, y)| seg_match(x, y) || seg_match(y, x))
    }

    /// The instances of the mount point in `root`: concrete path and node.
    pub fn instances<'n>(&self, root: &'n Node) -> Vec<(Path, &'n Node)> {
        let mut cur = vec![(Path::root(), root)];
        for seg in self.at.segments() {
            let mut next = Vec::new();
            for (p, n) in cur {
                match seg {
                    Seg::Keys(_) => {
                        for (s, e) in n.entries() {
                            if seg_match(seg, &s) {
                                next.push((p.join(s), e));
                            }
                        }
                    }
                    _ => {
                        if let Some(c) = n.child(seg) {
                            next.push((p.join(seg.clone()), c));
                        }
                    }
                }
            }
            cur = next;
        }
        cur
    }

    /// Take the instances of the mount point out of a document that is about
    /// to be written at `here`; `rest` is the pattern below `here`. A list on
    /// the way is stored as a keyed list, so its entries can be addressed.
    pub fn extract(
        &self,
        node: &mut Node,
        rest: &[Seg],
        here: &mut Path,
        out: &mut Vec<(Path, Node)>,
    ) {
        match rest.split_first() {
            None => {}
            Some((Seg::Key(k), [])) => {
                let taken = match &mut node.value {
                    Value::Map(m) => m.remove(k),
                    Value::OMap(m) => m.shift_remove(k),
                    _ => None,
                };
                if let Some(n) = taken {
                    out.push((here.join(Seg::Key(k.clone())), n));
                }
            }
            Some((Seg::Key(k), tail)) => {
                if let Some(c) = node.child_mut(&Seg::Key(k.clone())) {
                    here.push(Seg::Key(k.clone()));
                    self.extract(c, tail, here, out);
                    here.pop();
                }
            }
            Some((pat @ Seg::Keys(p), tail)) => {
                if node.schema().is_none() {
                    let keys = p.iter().map(|(k, _)| k.clone()).collect();
                    node.set_tag(Some(
                        Schema::List {
                            keys,
                            user_ordered: false,
                        }
                        .tag(),
                    ));
                }
                let items: Vec<&mut Node> = match &mut node.value {
                    Value::Seq(q) => q.iter_mut().collect(),
                    Value::Map(m) => m.values_mut().collect(),
                    Value::OMap(m) => m.values_mut().collect(),
                    Value::Scalar(_) => Vec::new(),
                };
                for item in items {
                    let actual: Option<Vec<(String, String)>> = p
                        .iter()
                        .map(|(k, _)| {
                            item.get(k)
                                .and_then(Node::as_str)
                                .map(|v| (k.clone(), v.to_owned()))
                        })
                        .collect();
                    let Some(actual) = actual else { continue };
                    let seg = Seg::Keys(actual);
                    if seg_match(pat, &seg) {
                        here.push(seg);
                        self.extract(item, tail, here, out);
                        here.pop();
                    }
                }
            }
            Some(_) => {}
        }
    }
}

/// Remove the node at the concrete path `p` from `root`, if there.
pub(crate) fn remove_at(root: &mut Node, p: &Path) {
    let parent = p.parent();
    let (Some(Seg::Key(k)), Some(node)) = (p.segments().last(), root_child_mut(root, &parent))
    else {
        return;
    };
    match &mut node.value {
        Value::Map(m) => {
            m.remove(k);
        }
        Value::OMap(m) => {
            m.shift_remove(k);
        }
        _ => {}
    }
}

fn root_child_mut<'n>(root: &'n mut Node, p: &Path) -> Option<&'n mut Node> {
    let mut cur = root;
    for seg in p.segments() {
        cur = cur.child_mut(seg)?;
    }
    Some(cur)
}
