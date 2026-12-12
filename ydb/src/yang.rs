//! YANG data-node semantics carried by `!yang!` tags.
//!
//! YAML has no notion of YANG node types, so ydb records them as tags on the
//! nodes. The tags travel with the data (YAML in and out, IPC), so a tree
//! keeps its YANG shape without a separate schema.
//!
//! | YANG                         | tag                               | stored as |
//! |------------------------------|-----------------------------------|-----------|
//! | container                    | (none) or `!yang!container`       | mapping |
//! | presence container           | `!yang!presence`                  | mapping |
//! | list, `key "a b"`            | `!yang!list:a;b`                  | entries keyed by key values, ordered by key |
//! | list, `ordered-by user`      | `!yang!user-list:a;b`             | entries keyed by key values, insertion order |
//! | leaf-list                    | `!yang!leaf-list`                 | sequence of unique values |
//! | leaf-list, `ordered-by user` | `!yang!user-leaf-list`            | sequence of unique values |
//! | anydata                      | `!yang!anydata`                   | any subtree |
//! | leaf of a built-in type      | `!yang!uint16`, `!yang!boolean`… | scalar, validated on write |
//!
//! `!!` (the YAML core namespace, `tag:yaml.org,2002:`) is reserved for YAML's
//! own types, so the YANG types use their own `!yang!` handle. It works with
//! or without a `%TAG !yang! ...` directive; output carries the directive so
//! other YAML tools accept it.
//!
//! Lists are written in YAML as a sequence of entries (the RFC 7951 shape),
//! or in libydb style as a mapping from key value to entry:
//!
//! ```yaml
//! interfaces:
//!   interface: !yang!list:name
//!     - name: eth0
//!       mtu: !yang!uint16 1500
//!     - name: eth1
//! ```
//!
//! and addressed with key predicates: `.interfaces.interface[name=eth0].mtu`
//! or `/interfaces/interface[name=eth0]/mtu`.

use crate::names::Names;
use std::cmp::Ordering;

use indexmap::IndexMap;

use crate::error::{Error, Result};
use crate::node::{Node, Value};
use crate::path::Seg;

/// Tag prefix for YANG node types (shown as `!yang!`).
pub(crate) const YANG_PREFIX: &str = "tag:github.com/neoul/ydb-rs/yang/";

/// Separator between key values in a list entry's internal key.
const KEY_SEP: char = '\u{1f}';

/// A YANG built-in leaf type that ydb can check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum LeafType {
    Int8,
    Int16,
    Int32,
    Int64,
    Uint8,
    Uint16,
    Uint32,
    Uint64,
    Decimal64,
    Boolean,
    Empty,
    String,
    Enumeration,
    Bits,
    Binary,
    Identityref,
    InstanceIdentifier,
    Leafref,
    Union,
}

const LEAF_TYPES: &[(&str, LeafType)] = &[
    ("int8", LeafType::Int8),
    ("int16", LeafType::Int16),
    ("int32", LeafType::Int32),
    ("int64", LeafType::Int64),
    ("uint8", LeafType::Uint8),
    ("uint16", LeafType::Uint16),
    ("uint32", LeafType::Uint32),
    ("uint64", LeafType::Uint64),
    ("decimal64", LeafType::Decimal64),
    ("boolean", LeafType::Boolean),
    ("empty", LeafType::Empty),
    ("string", LeafType::String),
    ("enumeration", LeafType::Enumeration),
    ("bits", LeafType::Bits),
    ("binary", LeafType::Binary),
    ("identityref", LeafType::Identityref),
    ("instance-identifier", LeafType::InstanceIdentifier),
    ("leafref", LeafType::Leafref),
    ("union", LeafType::Union),
];

impl LeafType {
    /// The YANG type name.
    pub fn name(self) -> &'static str {
        LEAF_TYPES
            .iter()
            .find(|(_, t)| *t == self)
            .map(|(n, _)| *n)
            .unwrap()
    }

    pub(crate) fn from_name(n: &str) -> Option<LeafType> {
        LEAF_TYPES
            .iter()
            .find(|(name, _)| *name == n)
            .map(|(_, t)| *t)
    }

    fn int_range(self) -> Option<(i128, i128)> {
        Some(match self {
            LeafType::Int8 => (i8::MIN as i128, i8::MAX as i128),
            LeafType::Int16 => (i16::MIN as i128, i16::MAX as i128),
            LeafType::Int32 => (i32::MIN as i128, i32::MAX as i128),
            LeafType::Int64 => (i64::MIN as i128, i64::MAX as i128),
            LeafType::Uint8 => (0, u8::MAX as i128),
            LeafType::Uint16 => (0, u16::MAX as i128),
            LeafType::Uint32 => (0, u32::MAX as i128),
            LeafType::Uint64 => (0, u64::MAX as i128),
            _ => return None,
        })
    }

    /// Check a value against the type's lexical space (RFC 7950 §9).
    pub fn validate(self, v: &str) -> std::result::Result<(), String> {
        if let Some((lo, hi)) = self.int_range() {
            return match parse_yang_int(v) {
                Some(n) if n >= lo && n <= hi => Ok(()),
                Some(_) => Err(format!("`{v}` is out of range for {}", self.name())),
                None => Err(format!("`{v}` is not a valid {}", self.name())),
            };
        }
        match self {
            LeafType::Boolean if v != "true" && v != "false" => {
                Err(format!("`{v}` is not a boolean (true/false)"))
            }
            LeafType::Empty if !v.is_empty() => {
                Err(format!("a leaf of type empty has no value (got `{v}`)"))
            }
            LeafType::Decimal64 if !is_decimal(v) => Err(format!("`{v}` is not a valid decimal64")),
            _ => Ok(()),
        }
    }

    /// The RFC 7951 JSON value of a (valid) leaf.
    pub fn json(self, v: &str) -> serde_json::Value {
        use serde_json::Value as J;
        match self {
            LeafType::Int8 | LeafType::Int16 | LeafType::Int32 => {
                parse_yang_int(v).map_or_else(|| J::String(v.into()), |n| J::from(n as i64))
            }
            LeafType::Uint8 | LeafType::Uint16 | LeafType::Uint32 => {
                parse_yang_int(v).map_or_else(|| J::String(v.into()), |n| J::from(n as u64))
            }
            // RFC 7951 §6.1: 64-bit integers and decimal64 are JSON strings.
            LeafType::Int64 | LeafType::Uint64 => {
                J::String(parse_yang_int(v).map_or_else(|| v.to_owned(), |n| n.to_string()))
            }
            LeafType::Boolean => J::Bool(v == "true"),
            LeafType::Empty => J::Array(vec![J::Null]),
            _ => J::String(v.into()),
        }
    }
}

/// Integer lexical forms of RFC 7950 §9.2.1: decimal, `0x` hex, `0` octal.
pub(crate) fn parse_yang_int(v: &str) -> Option<i128> {
    let (neg, body) = match v.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, v.strip_prefix('+').unwrap_or(v)),
    };
    if body.is_empty() {
        return None;
    }
    let n = if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i128::from_str_radix(h, 16).ok()?
    } else if body.len() > 1 && body.starts_with('0') {
        i128::from_str_radix(&body[1..], 8).ok()?
    } else if body.bytes().all(|b| b.is_ascii_digit()) {
        body.parse().ok()?
    } else {
        return None;
    };
    Some(if neg { -n } else { n })
}

pub(crate) fn is_decimal(v: &str) -> bool {
    let b = v.strip_prefix('-').unwrap_or(v);
    let (i, f) = b.split_once('.').unwrap_or((b, "0"));
    !i.is_empty()
        && !f.is_empty()
        && i.bytes().all(|c| c.is_ascii_digit())
        && f.bytes().all(|c| c.is_ascii_digit())
}

/// The YANG meaning of a node, read from its tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Schema {
    /// `container` (no presence).
    Container,
    /// `container` with `presence`.
    Presence,
    /// `anydata`.
    Anydata,
    /// `list` with its keys, in `key` statement order.
    List {
        /// Key leaf names.
        keys: Vec<String>,
        /// `ordered-by user` (entries keep insertion order).
        user_ordered: bool,
    },
    /// `leaf-list`.
    LeafList {
        /// `ordered-by user`.
        user_ordered: bool,
    },
    /// `leaf` of a built-in type.
    Leaf(LeafType),
}

impl Schema {
    /// Interpret a tag in short form (`!yang!list:name`).
    pub fn from_tag(tag: &str) -> Option<Schema> {
        let body = tag.strip_prefix("!yang!")?;
        let (head, args) = body.split_once(':').unwrap_or((body, ""));
        let keys = || -> Vec<String> {
            args.split(';')
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
                .collect()
        };
        Some(match head {
            "container" => Schema::Container,
            "presence" => Schema::Presence,
            "anydata" | "anyxml" => Schema::Anydata,
            "list" => Schema::List {
                keys: keys(),
                user_ordered: false,
            },
            "user-list" => Schema::List {
                keys: keys(),
                user_ordered: true,
            },
            "leaf-list" => Schema::LeafList {
                user_ordered: false,
            },
            "user-leaf-list" => Schema::LeafList { user_ordered: true },
            t => Schema::Leaf(LeafType::from_name(t)?),
        })
    }

    /// The short tag for this schema.
    pub fn tag(&self) -> String {
        match self {
            Schema::Container => "!yang!container".into(),
            Schema::Presence => "!yang!presence".into(),
            Schema::Anydata => "!yang!anydata".into(),
            Schema::List { keys, user_ordered } => {
                format!(
                    "!yang!{}:{}",
                    if *user_ordered { "user-list" } else { "list" },
                    keys.join(";")
                )
            }
            Schema::LeafList {
                user_ordered: false,
            } => "!yang!leaf-list".into(),
            Schema::LeafList { user_ordered: true } => "!yang!user-leaf-list".into(),
            Schema::Leaf(t) => format!("!yang!{}", t.name()),
        }
    }

    /// An empty node of this schema.
    pub fn empty_node(&self) -> Node {
        let n = match self {
            Schema::List { .. } => Node::omap(),
            Schema::LeafList { .. } => Node::seq(),
            Schema::Leaf(_) => Node::null(),
            _ => Node::map(),
        };
        n.with_tag(self.tag())
    }
}

/// Key names of a keyed list node.
pub(crate) fn list_keys(n: &Node) -> Option<(&Node, Vec<String>, bool)> {
    match n.schema()? {
        Schema::List { keys, user_ordered } if !keys.is_empty() => Some((n, keys, user_ordered)),
        _ => None,
    }
}

/// Internal mapping key of a list entry from its key values (in key order).
pub(crate) fn entry_key<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for (i, v) in values.into_iter().enumerate() {
        if i > 0 {
            out.push(KEY_SEP);
        }
        out.push_str(v);
    }
    out
}

/// Key values of an entry, read from its key leaves.
pub(crate) fn key_values<'a>(entry: &'a Node, keys: &[String]) -> Option<Vec<&'a str>> {
    keys.iter()
        .map(|k| entry.get(k).and_then(Node::as_str))
        .collect()
}

/// Path segment for the entry stored under `internal` in a list with `keys`.
pub(crate) fn entry_seg(keys: &[String], internal: &str) -> Seg {
    let vals: Vec<&str> = if keys.len() == 1 {
        vec![internal]
    } else {
        internal.split(KEY_SEP).collect()
    };
    Seg::Keys(
        keys.iter()
            .cloned()
            .zip(vals.into_iter().map(str::to_owned))
            .collect(),
    )
}

/// Internal key for a segment addressing an entry of a list with `keys`.
/// `Seg::Keys` must name every key; `Seg::Key` is taken as the internal key
/// (libydb-style `/interface/eth0`).
pub(crate) fn seg_entry_key(keys: &[String], seg: &Seg) -> Result<(String, Vec<(String, String)>)> {
    match seg {
        Seg::Keys(kv) => {
            let mut vals = Vec::with_capacity(keys.len());
            for k in keys {
                let v = kv
                    .iter()
                    .find(|(n, _)| n == k)
                    .map(|(_, v)| v.as_str())
                    .ok_or_else(|| {
                        Error::PathMismatch(format!(
                            "list key `{k}` is missing in `{}`",
                            Seg::Keys(kv.clone())
                        ))
                    })?;
                vals.push(v);
            }
            if let Some((n, _)) = kv.iter().find(|(n, _)| !keys.contains(n)) {
                return Err(Error::PathMismatch(format!(
                    "`{n}` is not a key of this list (keys: {})",
                    keys.join(", ")
                )));
            }
            let internal = entry_key(vals.iter().copied());
            Ok((
                internal,
                keys.iter()
                    .cloned()
                    .zip(vals.into_iter().map(str::to_owned))
                    .collect(),
            ))
        }
        other => {
            let internal = other.as_key().into_owned();
            let vals: Vec<String> = if keys.len() == 1 {
                vec![internal.clone()]
            } else {
                internal.split(KEY_SEP).map(str::to_owned).collect()
            };
            if vals.len() != keys.len() {
                return Err(Error::PathMismatch(format!(
                    "`{}` does not name every key of the list ({})",
                    other.as_key(),
                    keys.join(", ")
                )));
            }
            Ok((internal, keys.iter().cloned().zip(vals).collect()))
        }
    }
}

/// A new list entry holding just its key leaves.
pub(crate) fn new_entry(kv: &[(String, String)]) -> Node {
    let mut e = Node::map();
    for (k, v) in kv {
        e.insert(k.clone(), Node::scalar(v.clone()));
    }
    e
}

/// Compare strings with digit runs compared by value (`eth2` < `eth10`).
pub(crate) fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    loop {
        match (x.first(), y.first()) {
            (None, None) => return a.cmp(b),
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let lx = x.iter().take_while(|b| b.is_ascii_digit()).count();
                let ly = y.iter().take_while(|b| b.is_ascii_digit()).count();
                let (nx, ny) = (trim_zeros(&x[..lx]), trim_zeros(&y[..ly]));
                let o = nx.len().cmp(&ny.len()).then_with(|| nx.cmp(ny));
                if o != Ordering::Equal {
                    return o;
                }
                x = &x[lx..];
                y = &y[ly..];
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(d);
                }
                x = &x[1..];
                y = &y[1..];
            }
        }
    }
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|b| **b == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

/// Order of two internal entry keys (key by key, naturally).
pub(crate) fn entry_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.split(KEY_SEP);
    let mut ib = b.split(KEY_SEP);
    loop {
        match (ia.next(), ib.next()) {
            (Some(x), Some(y)) => match natural_cmp(x, y) {
                Ordering::Equal => continue,
                o => return o,
            },
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
        }
    }
}

/// Insert an entry into a list's storage at its place.
pub(crate) fn insert_entry(
    entries: &mut Names<IndexMap<String, Node>>,
    user_ordered: bool,
    k: String,
    v: Node,
) {
    if user_ordered || entries.contains_key(&k) {
        entries.insert(k, v);
        return;
    }
    let pos = entries
        .keys()
        .position(|e| entry_cmp(e, &k) == Ordering::Greater)
        .unwrap_or(entries.len());
    entries.shift_insert(pos, k, v);
}

/// Bring a node (and its subtree) into the storage form its `!yang!` tags
/// call for: lists become entries keyed by key values, leaf-lists drop
/// duplicates, typed leaves are validated.
pub(crate) fn normalize(node: &mut Node) -> Result<()> {
    match node.schema() {
        Some(Schema::List { keys, user_ordered }) if !keys.is_empty() => {
            let value = std::mem::replace(&mut node.value, Value::OMap(Default::default()));
            let mut entries: Names<IndexMap<String, Node>> = Default::default();
            let items: Vec<(Option<String>, Node)> = match value {
                Value::Seq(q) => q.into_iter().map(|e| (None, e)).collect(),
                Value::Map(m) => m.into_iter().map(|(k, e)| (Some(k), e)).collect(),
                Value::OMap(m) => m.into_iter().map(|(k, e)| (Some(k), e)).collect(),
                Value::Scalar(s) if s.is_empty() => Vec::new(),
                Value::Scalar(s) => {
                    return Err(Error::Validation(format!(
                        "list expected, found scalar `{s}`"
                    )))
                }
            };
            for (map_key, mut e) in items {
                if e.is_delete_marker() {
                    // `name: !ydb!delete` style entries are only meaningful in a mapping.
                    if let Some(k) = map_key {
                        entries.insert(k, e);
                    }
                    continue;
                }
                if e.is_scalar() && e.is_empty() {
                    e = Node::map();
                }
                if !e.is_mapping() {
                    return Err(Error::Validation(format!(
                        "list entries must be mappings (keys: {})",
                        keys.join(", ")
                    )));
                }
                // libydb style `interface: {eth0: {...}}`: the mapping key is the key value.
                if let (Some(mk), true) = (&map_key, key_values(&e, &keys).is_none()) {
                    let (_, kv) = seg_entry_key(&keys, &Seg::Key(mk.clone()))?;
                    for (k, v) in kv {
                        if e.get(&k).is_none() {
                            e.insert(k, Node::scalar(v));
                        }
                    }
                }
                let vals = key_values(&e, &keys).ok_or_else(|| {
                    Error::Validation(format!(
                        "list entry lacks key leaf ({}): {}",
                        keys.join(", "),
                        e.to_yaml().trim()
                    ))
                })?;
                let k = entry_key(vals);
                normalize(&mut e)?;
                match entries.get_mut(&k) {
                    Some(existing) => merge_plain(existing, e),
                    None => insert_entry(&mut entries, user_ordered, k, e),
                }
            }
            node.value = Value::OMap(entries);
            Ok(())
        }
        Some(Schema::LeafList { .. }) => {
            if let Value::Scalar(s) = &node.value {
                node.value = if s.is_empty() {
                    Value::Seq(Default::default())
                } else {
                    Value::Seq([Node::scalar(s.clone())].into())
                };
            }
            if let Value::Seq(q) = &mut node.value {
                let mut seen = std::collections::HashSet::new();
                q.retain(|v| v.as_str().is_none_or(|s| seen.insert(s.to_owned())));
                for v in q.iter() {
                    if !v.is_scalar() {
                        return Err(Error::Validation("leaf-list values must be scalars".into()));
                    }
                }
            }
            Ok(())
        }
        Some(Schema::Leaf(t)) => match node.as_str() {
            Some(v) => t.validate(v).map_err(Error::Validation),
            None => Err(Error::Validation(format!(
                "a leaf of type {} must be a scalar",
                t.name()
            ))),
        },
        _ => {
            match &mut node.value {
                Value::Scalar(_) => {}
                Value::Map(m) => m.values_mut().try_for_each(normalize)?,
                Value::OMap(m) => m.values_mut().try_for_each(normalize)?,
                Value::Seq(q) => q.iter_mut().try_for_each(normalize)?,
            }
            Ok(())
        }
    }
}

/// Merge `src` into `dst` without change tracking (duplicate entries in input).
fn merge_plain(dst: &mut Node, src: Node) {
    match (&mut dst.value, src.value) {
        (Value::Map(_) | Value::OMap(_), Value::Map(m)) => {
            for (k, v) in m {
                merge_child(dst, k, v);
            }
        }
        (Value::Map(_) | Value::OMap(_), Value::OMap(m)) => {
            for (k, v) in m {
                merge_child(dst, k, v);
            }
        }
        (_, v) => dst.value = v,
    }
}

fn merge_child(dst: &mut Node, k: String, v: Node) {
    if let Some(d) = dst.child_mut(&Seg::Key(k.clone())) {
        merge_plain(d, v);
    } else {
        dst.insert(k, v);
    }
}

/// Give an untagged incoming node the schema of the node it is merged into.
pub(crate) fn adopt(target: &Node, src: &mut Node) -> Result<()> {
    if src.tag.is_some() {
        return Ok(());
    }
    match target.schema() {
        Some(s @ (Schema::List { .. } | Schema::LeafList { .. })) if src.is_branch() => {
            src.tag = Some(s.tag());
            normalize(src)
        }
        Some(s @ Schema::Leaf(_)) if src.is_scalar() => {
            src.tag = Some(s.tag());
            normalize(src)
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags() {
        assert_eq!(
            Schema::from_tag("!yang!list:name;type"),
            Some(Schema::List {
                keys: vec!["name".into(), "type".into()],
                user_ordered: false
            })
        );
        assert_eq!(
            Schema::from_tag("!yang!user-leaf-list"),
            Some(Schema::LeafList { user_ordered: true })
        );
        assert_eq!(
            Schema::from_tag("!yang!uint16"),
            Some(Schema::Leaf(LeafType::Uint16))
        );
        assert_eq!(Schema::from_tag("!yang!nope"), None);
        assert_eq!(Schema::from_tag("!!str"), None);
        let s = Schema::List {
            keys: vec!["a".into()],
            user_ordered: true,
        };
        assert_eq!(Schema::from_tag(&s.tag()), Some(s));
    }

    #[test]
    fn leaf_types() {
        assert!(LeafType::Uint8.validate("255").is_ok());
        assert!(LeafType::Uint8.validate("256").is_err());
        assert!(LeafType::Int8.validate("-0x80").is_ok());
        assert!(LeafType::Int16.validate("010").is_ok()); // octal 8
        assert_eq!(LeafType::Int16.json("010"), serde_json::json!(8));
        assert!(LeafType::Boolean.validate("yes").is_err());
        assert!(LeafType::Empty.validate("").is_ok());
        assert!(LeafType::Decimal64.validate("-1.50").is_ok());
        assert!(LeafType::Decimal64.validate("1e3").is_err());
        assert_eq!(
            LeafType::Uint64.json("18446744073709551615"),
            serde_json::json!("18446744073709551615")
        );
        assert_eq!(LeafType::Empty.json(""), serde_json::json!([null]));
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["eth10", "eth2", "eth1", "eth02", "a"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(v, ["a", "eth1", "eth02", "eth2", "eth10"]);
        assert_eq!(
            entry_cmp(&entry_key(["1", "b"]), &entry_key(["1", "a"])),
            Ordering::Greater
        );
    }

    #[test]
    fn normalize_list_forms() {
        let mut n = Node::from_yaml(
            "!yang!list:name\n- {name: eth10, mtu: 1}\n- {name: eth2}\n- {name: eth10, up: true}\n",
        )
        .unwrap();
        normalize(&mut n).unwrap();
        let keys: Vec<String> = n.children().map(|(k, _)| k.to_string()).collect();
        assert_eq!(keys, ["eth2", "eth10"]);
        assert_eq!(n.get("eth10").unwrap().len(), 3); // duplicates merged
        let mut m = Node::from_yaml("!yang!list:name\neth0: {mtu: 9}\n").unwrap();
        normalize(&mut m).unwrap();
        assert_eq!(
            m.get("eth0").unwrap().get("name").unwrap().as_str(),
            Some("eth0")
        );
        let mut bad = Node::from_yaml("!yang!list:name\n- {mtu: 1}\n").unwrap();
        assert!(normalize(&mut bad).is_err());
        let mut ll = Node::from_yaml("!yang!leaf-list [a, b, a]\n").unwrap();
        normalize(&mut ll).unwrap();
        assert_eq!(ll.len(), 2);
        let mut t = Node::from_yaml("x: !yang!uint8 300\n").unwrap();
        assert!(normalize(&mut t).is_err());
    }
}
