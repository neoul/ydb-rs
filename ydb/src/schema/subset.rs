//! The subset of a schema: the part that a subscription pattern can match, as a tree of plain
//! values, and the schema that a peer builds from it (docs/peer-schema-design.md).
//!
//! A subset has what the `syntax` check needs: the node kinds, the keys of the lists and the
//! types. It has no XPath expression. An `identityref` has the names that it accepts, and
//! a `leafref` has the type of the leaf that its path points to (RFC 7950 §9.9).

use super::data::Env;
use super::types::{ErrorText, Num, Type, TypeEnv};
use super::{leafref_names, SKind, SNode, SchemaSet};
use crate::error::{Error, Result};
use crate::ipc::hub::path::{parse_pattern, Seg};
use crate::node::{Kind, Node};
use crate::yang::LeafType;

/// A `leafref` that points to a `leafref` is followed this number of times.
const MAX_LEAFREFS: usize = 8;

/// The places in a pattern that the walk can be at.
type States<'a> = Vec<&'a [Seg]>;

/// The states, and those that come from them when a `**` matches no level.
fn closure<'a>(states: &[&'a [Seg]]) -> States<'a> {
    let mut out: States = Vec::new();
    for state in states {
        let mut state = *state;
        loop {
            // Each state is an end part of one pattern, so its length says which one it is.
            if !out.iter().any(|s| s.len() == state.len()) {
                out.push(state);
            }
            match state.first() {
                Some(Seg::Any) => state = &state[1..],
                _ => break,
            }
        }
    }
    out
}

/// True if the pattern matches the node that the walk is at.
fn done(states: &[&[Seg]]) -> bool {
    closure(states).iter().any(|s| s.is_empty())
}

/// True if the level `text` of a pattern names the node `name`. A module name in the
/// pattern does not count, as in the hub: the paths of the data have no module names, so
/// the hub sends the data of `/ifs` for the pattern `/x:ifs` too.
fn named(text: &str, name: &str) -> bool {
    match text.split_once(':') {
        Some((_, local)) => local == name,
        None => text == name,
    }
}

/// The states after one level. `node` is the name and the module of a data node. `None` is
/// an entry of a list or a value of a leaf-list: each level of a pattern matches it.
fn step<'a>(states: &[&'a [Seg]], node: Option<(&str, &str)>) -> States<'a> {
    let mut out: States = Vec::new();
    for state in closure(states) {
        let next = match (state.first(), node) {
            (Some(Seg::Any), _) => state,
            (Some(Seg::One), _) | (Some(Seg::Lit(_)), None) => &state[1..],
            (Some(Seg::Lit(l)), Some((name, _))) if named(l, name) => &state[1..],
            _ => continue,
        };
        if !out.iter().any(|s| s.len() == next.len()) {
            out.push(next);
        }
    }
    out
}

fn scalar(v: impl ToString) -> Node {
    Node::scalar(v.to_string())
}

fn seq(items: impl IntoIterator<Item = Node>) -> Node {
    let mut out = Node::seq();
    for item in items {
        out.push(item);
    }
    out
}

fn number(n: Num) -> Node {
    match n {
        Num::Int(i) => scalar(i),
        // `{:?}` keeps the point, so the reader knows that it is a decimal number
        Num::Dec(d) => scalar(format!("{d:?}")),
    }
}

fn texts(list: &[ErrorText], len: usize) -> Option<Node> {
    if list.iter().all(|t| *t == ErrorText::default()) {
        return None;
    }
    let mut list = list.to_vec();
    list.resize(len, ErrorText::default());
    Some(seq(list.iter().map(|t| text_into(Node::map(), t))))
}

fn text_into(mut node: Node, text: &ErrorText) -> Node {
    if let Some(m) = &text.message {
        node.insert("message", scalar(m));
    }
    if let Some(t) = &text.app_tag {
        node.insert("app_tag", scalar(t));
    }
    node
}

struct Subsetter<'a> {
    set: &'a SchemaSet,
}

impl Subsetter<'_> {
    /// The subset of the nodes `list`. Without `states`, each node goes in with all below it.
    fn nodes(
        &self,
        list: &[SNode],
        states: Option<&[&[Seg]]>,
        module: &str,
        names: &mut Vec<String>,
    ) -> Vec<Node> {
        list.iter()
            .filter_map(|n| self.node(n, states, module, names).map(|(node, _)| node))
            .collect()
    }

    /// The subset of one node, and true if the pattern matches it or a node below it.
    fn node(
        &self,
        n: &SNode,
        states: Option<&[&[Seg]]>,
        module: &str,
        names: &mut Vec<String>,
    ) -> Option<(Node, bool)> {
        let kind = match &n.kind {
            SKind::Container { .. } => "container",
            SKind::List { .. } => "list",
            SKind::LeafList { .. } => "leaf-list",
            SKind::Leaf { .. } => "leaf",
            SKind::Choice { .. } => "choice",
            SKind::Case => "case",
            SKind::Anydata => "anydata",
            _ => return None,
        };
        let mut out = Node::map();
        out.insert("name", scalar(&n.name));
        if n.module != module {
            out.insert("module", scalar(&n.module));
        }
        out.insert("kind", scalar(kind));
        if !n.is_data() {
            // a choice and a case are no levels of a path
            let children = self.nodes(&n.children, states, &n.module, names);
            if children.is_empty() && states.is_some() {
                return None;
            }
            if matches!(
                n.kind,
                SKind::Choice {
                    mandatory: true,
                    ..
                }
            ) {
                out.insert("mandatory", scalar(true));
            }
            if !children.is_empty() {
                out.insert("children", seq(children));
            }
            return Some((out, true));
        }
        // `None`: the node goes in with all below it
        let below: Option<States> = match states {
            None => None,
            Some(states) => {
                let after = step(states, Some((&n.name, &n.module)));
                if after.is_empty() {
                    return None;
                }
                (!done(&after)).then_some(after)
            }
        };
        names.push(n.name.clone());
        let found = match (&n.kind, below) {
            (_, None) => {
                self.all(n, &mut out, names);
                true
            }
            (SKind::Container { .. }, Some(after)) => {
                let children = self.nodes(&n.children, Some(&after), &n.module, names);
                let found = !children.is_empty();
                out.insert("children", seq(children));
                found
            }
            (SKind::List { keys, .. }, Some(after)) => {
                let entry = step(&after, None);
                if entry.is_empty() {
                    false
                } else if done(&entry) {
                    self.all(n, &mut out, names);
                    true
                } else {
                    self.on_the_way(n, keys, &entry, &mut out, names)
                }
            }
            (SKind::LeafList { .. }, Some(after)) => {
                let found = done(&step(&after, None));
                if found {
                    self.all(n, &mut out, names);
                }
                found
            }
            // the content of an anydata node has no schema
            (SKind::Anydata, Some(_)) => {
                self.all(n, &mut out, names);
                true
            }
            _ => false,
        };
        names.pop();
        found.then_some((out, true))
    }

    /// A list that the pattern goes through: its keys, its key leaves, and the children
    /// that the pattern can match. True if there is such a child.
    fn on_the_way(
        &self,
        n: &SNode,
        keys: &[String],
        entry: &[&[Seg]],
        out: &mut Node,
        names: &mut Vec<String>,
    ) -> bool {
        out.insert("keys", seq(keys.iter().map(scalar)));
        let mut found = false;
        let mut children = Vec::new();
        for child in &n.children {
            let matched = self.node(child, Some(entry), &n.module, names);
            found |= matched.is_some();
            let key = matches!(child.kind, SKind::Leaf { .. }) && keys.contains(&child.name);
            // a path with the keys of an entry needs the types of the key leaves
            let kept = match (matched, key) {
                (Some(m), _) => Some(m),
                (None, true) => self.node(child, None, &n.module, names),
                (None, false) => None,
            };
            children.extend(kept.map(|(node, _)| node));
        }
        out.insert("children", seq(children));
        found
    }

    /// All the fields of a node, and all the nodes below it.
    fn all(&self, n: &SNode, out: &mut Node, names: &mut Vec<String>) {
        if !n.config {
            out.insert("config", scalar(false));
        }
        if n.when {
            out.insert("when", scalar(true));
        }
        let ordered = |out: &mut Node, user: bool, min: u64, max: Option<u64>| {
            if user {
                out.insert("ordered_by", scalar("user"));
            }
            if min > 0 {
                out.insert("min", scalar(min));
            }
            if let Some(max) = max {
                out.insert("max", scalar(max));
            }
        };
        match &n.kind {
            SKind::Container { presence: true } => {
                out.insert("presence", scalar(true));
            }
            SKind::List {
                keys,
                user_ordered,
                min,
                max,
                unique,
            } => {
                out.insert("keys", seq(keys.iter().map(scalar)));
                ordered(out, *user_ordered, *min, *max);
                if !unique.is_empty() {
                    let sets = unique.iter().map(|u| seq(u.iter().map(scalar)));
                    out.insert("unique", seq(sets));
                }
            }
            SKind::LeafList {
                ty,
                user_ordered,
                min,
                max,
                ..
            } => {
                out.insert("type", self.ty(ty, names, 0));
                ordered(out, *user_ordered, *min, *max);
                if n.repeats() {
                    out.insert("repeats", scalar(true));
                }
            }
            SKind::Leaf { ty, mandatory, .. } => {
                out.insert("type", self.ty(ty, names, 0));
                if *mandatory {
                    out.insert("mandatory", scalar(true));
                }
            }
            _ => {}
        }
        let children = self.nodes(&n.children, None, &n.module, names);
        if !children.is_empty() {
            out.insert("children", seq(children));
        }
    }

    /// A type. `names` are the names of the data nodes from the root to its leaf.
    fn ty(&self, ty: &Type, names: &[String], leafrefs: usize) -> Node {
        let mut out = Node::map();
        out.insert("base", scalar(ty.base.name()));
        if ty.name != ty.base.name() {
            out.insert("name", scalar(&ty.name));
        }
        if !ty.ranges.is_empty() {
            let pair = |(a, b): &(Num, Num)| seq([number(*a), number(*b)]);
            let levels = ty.ranges.iter().map(|set| seq(set.iter().map(pair)));
            out.insert("range", seq(levels));
            if let Some(t) = texts(&ty.range_texts, ty.ranges.len()) {
                out.insert("range_text", t);
            }
        }
        if !ty.lengths.is_empty() {
            let pair = |(a, b): &(u64, u64)| seq([scalar(a), scalar(b)]);
            let levels = ty.lengths.iter().map(|set| seq(set.iter().map(pair)));
            out.insert("length", seq(levels));
            if let Some(t) = texts(&ty.length_texts, ty.lengths.len()) {
                out.insert("length_text", t);
            }
        }
        if !ty.patterns.is_empty() {
            let one = |p: &super::types::Pattern| {
                let mut node = Node::map();
                node.insert("re", scalar(&p.source));
                if p.invert {
                    node.insert("invert", scalar(true));
                }
                text_into(node, &p.text)
            };
            out.insert("pattern", seq(ty.patterns.iter().map(one)));
        }
        if let Some(names) = &ty.enums {
            out.insert("enum", seq(names.iter().map(scalar)));
            out.insert("enum_value", seq(ty.enum_values.iter().map(scalar)));
        }
        if let Some(names) = &ty.bits {
            out.insert("bits", seq(names.iter().map(scalar)));
            out.insert("bit_position", seq(ty.bit_positions.iter().map(scalar)));
        }
        if let Some(digits) = ty.fraction_digits {
            out.insert("fraction_digits", scalar(digits));
        }
        if !ty.union.is_empty() {
            let members = ty.union.iter().map(|m| self.ty(m, names, leafrefs));
            out.insert("union", seq(members));
        }
        if ty.reject_noncharacters {
            out.insert("noncharacters", scalar("reject"));
        }
        match ty.base {
            LeafType::Identityref => {
                let allowed = match &ty.allowed {
                    Some(allowed) => allowed.clone(),
                    None => self.identities(ty, names),
                };
                if !allowed.is_empty() {
                    out.insert("identities", seq(allowed.iter().map(scalar)));
                }
            }
            LeafType::Leafref => {
                if let Some(target) = self.target(ty, names, leafrefs) {
                    out.insert("target", target);
                }
            }
            _ => {}
        }
        out
    }

    /// Each text that the `identityref` accepts: the name of an identity alone, with its
    /// module, and with a prefix of its module.
    fn identities(&self, ty: &Type, names: &[String]) -> Vec<String> {
        let env = Env {
            set: self.set,
            leaf: names.to_vec(),
        };
        let mut out = Vec::new();
        for (module, name) in self.set.identities.keys() {
            let prefixes = self.set.prefixes.iter().filter(|(_, m)| *m == module);
            let mut texts = vec![name.clone(), format!("{module}:{name}")];
            texts.extend(prefixes.map(|(p, _)| format!("{p}:{name}")));
            out.extend(
                texts
                    .into_iter()
                    .filter(|t| env.check_identity(t, &ty.bases, &ty.module).is_ok()),
            );
        }
        out.sort();
        out.dedup();
        out
    }

    /// The type of the leaf that a `leafref` points to. `None` if the schema does not have
    /// the leaf: the check then accepts each value, as the schema does.
    fn target(&self, ty: &Type, names: &[String], leafrefs: usize) -> Option<Node> {
        if let Some(target) = &ty.target {
            return Some(self.ty(target, names, leafrefs));
        }
        let to = leafref_names(ty, names)?;
        if to == names || leafrefs >= MAX_LEAFREFS {
            return None;
        }
        match &self.set.find_names(&to)?.kind {
            SKind::Leaf { ty, .. } | SKind::LeafList { ty, .. } => {
                Some(self.ty(ty, &to, leafrefs + 1))
            }
            _ => None,
        }
    }
}

fn bad(message: impl Into<String>) -> Error {
    Error::InvalidValue(format!("the subset of a schema: {}", message.into()))
}

fn text<'a>(n: &'a Node, key: &str) -> Result<Option<&'a str>> {
    match n.get(key) {
        None => Ok(None),
        Some(v) => match v.as_str() {
            Some(s) => Ok(Some(s)),
            None => Err(bad(format!("`{key}` is not a text"))),
        },
    }
}

fn flag(n: &Node, key: &str) -> Result<bool> {
    match text(n, key)? {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(o) => Err(bad(format!("`{key}: {o}` is not `true` or `false`"))),
    }
}

fn count<T: std::str::FromStr>(n: &Node, key: &str) -> Result<Option<T>> {
    match text(n, key)? {
        None => Ok(None),
        Some(s) => match s.parse() {
            Ok(v) => Ok(Some(v)),
            Err(_) => Err(bad(format!("`{key}: {s}` is not a number"))),
        },
    }
}

/// The items of the sequence at `key`. No items if the key is not there.
fn items<'a>(n: &'a Node, key: &str) -> Result<Vec<&'a Node>> {
    match n.get(key) {
        None => Ok(Vec::new()),
        Some(v) if v.kind() == Kind::Seq => Ok(v.children().map(|(_, c)| c).collect()),
        Some(_) => Err(bad(format!("`{key}` is not a list"))),
    }
}

fn strings(n: &Node, key: &str) -> Result<Vec<String>> {
    items(n, key)?
        .into_iter()
        .map(|v| match v.as_str() {
            Some(s) => Ok(s.to_owned()),
            None => Err(bad(format!("an item of `{key}` is not a text"))),
        })
        .collect()
}

/// The pairs of each level of a `range` or a `length`.
fn levels<T>(n: &Node, key: &str, read: impl Fn(&str) -> Option<T>) -> Result<Vec<Vec<(T, T)>>> {
    let wrong = || bad(format!("`{key}` is not a list of levels with pairs"));
    let one = |v: &Node| match v.as_str().map(&read) {
        Some(Some(x)) => Ok(x),
        Some(None) => Err(bad(format!(
            "`{}` is not a number of `{key}`",
            v.as_str().unwrap_or_default()
        ))),
        None => Err(wrong()),
    };
    let mut out = Vec::new();
    for level in items(n, key)? {
        if level.kind() != Kind::Seq {
            return Err(wrong());
        }
        let mut set = Vec::new();
        for pair in level.children().map(|(_, p)| p) {
            match (
                pair.kind(),
                pair.get_index(0),
                pair.get_index(1),
                pair.len(),
            ) {
                (Kind::Seq, Some(a), Some(b), 2) => set.push((one(a)?, one(b)?)),
                _ => return Err(wrong()),
            }
        }
        out.push(set);
    }
    Ok(out)
}

fn error_text(n: &Node) -> Result<ErrorText> {
    Ok(ErrorText {
        message: text(n, "message")?.map(str::to_owned),
        app_tag: text(n, "app_tag")?.map(str::to_owned),
    })
}

fn error_texts(n: &Node, key: &str) -> Result<Vec<ErrorText>> {
    items(n, key)?.into_iter().map(error_text).collect()
}

fn type_from(n: &Node, module: &str) -> Result<Type> {
    let base = text(n, "base")?.ok_or_else(|| bad("a type has no `base`"))?;
    let base =
        LeafType::from_name(base).ok_or_else(|| bad(format!("`{base}` is not a built-in type")))?;
    let mut ty = Type::builtin(base, module);
    if let Some(name) = text(n, "name")? {
        ty.name = name.to_owned();
    }
    let num = |s: &str| match s.parse::<i128>() {
        Ok(i) => Some(Num::Int(i)),
        Err(_) => s.parse::<f64>().ok().map(Num::Dec),
    };
    ty.ranges = levels(n, "range", num)?;
    ty.range_texts = error_texts(n, "range_text")?;
    ty.lengths = levels(n, "length", |s| s.parse::<u64>().ok())?;
    ty.length_texts = error_texts(n, "length_text")?;
    for p in items(n, "pattern")? {
        let re = text(p, "re")?.ok_or_else(|| bad("a pattern has no `re`"))?;
        // a pattern that the hub cannot enforce is not enforced here too
        ty.add_pattern(re, flag(p, "invert")?);
        if let Some(last) = ty.patterns.last_mut() {
            last.text = error_text(p)?;
        }
    }
    if n.get("enum").is_some() {
        ty.enums = Some(strings(n, "enum")?);
        ty.enum_values = numbers(n, "enum_value")?;
    }
    if n.get("bits").is_some() {
        ty.bits = Some(strings(n, "bits")?);
        ty.bit_positions = numbers(n, "bit_position")?;
    }
    ty.fraction_digits = count(n, "fraction_digits")?;
    for member in items(n, "union")? {
        ty.union.push(type_from(member, module)?);
    }
    ty.reject_noncharacters = match text(n, "noncharacters")? {
        None => false,
        Some("reject") => true,
        Some(o) => return Err(bad(format!("`noncharacters: {o}` is not `reject`"))),
    };
    match base {
        LeafType::Identityref => ty.allowed = Some(strings(n, "identities")?),
        LeafType::Leafref => {
            ty.target = match n.get("target") {
                Some(target) => Some(Box::new(type_from(target, module)?)),
                None => None,
            }
        }
        _ => {}
    }
    Ok(ty)
}

fn numbers<T: std::str::FromStr>(n: &Node, key: &str) -> Result<Vec<T>> {
    strings(n, key)?
        .iter()
        .map(|s| {
            s.parse()
                .map_err(|_| bad(format!("`{s}` is not a number of `{key}`")))
        })
        .collect()
}

fn node_from(n: &Node, parent: Option<&str>) -> Result<SNode> {
    if !n.is_mapping() {
        return Err(bad("a node is not a mapping"));
    }
    let name = text(n, "name")?.ok_or_else(|| bad("a node has no `name`"))?;
    let module = match (text(n, "module")?, parent) {
        (Some(m), _) | (None, Some(m)) => m.to_owned(),
        (None, None) => return Err(bad(format!("the node `{name}` has no `module`"))),
    };
    let ty = || match n.get("type") {
        Some(t) => type_from(t, &module),
        None => Err(bad(format!("the node `{name}` has no `type`"))),
    };
    let user_ordered = match text(n, "ordered_by")? {
        None | Some("system") => false,
        Some("user") => true,
        Some(o) => return Err(bad(format!("`ordered_by: {o}` is not `user` or `system`"))),
    };
    let min = count(n, "min")?.unwrap_or(0);
    let max = count(n, "max")?;
    let kind = match text(n, "kind")? {
        Some("container") => SKind::Container {
            presence: flag(n, "presence")?,
        },
        Some("list") => SKind::List {
            keys: strings(n, "keys")?,
            user_ordered,
            min,
            max,
            unique: items(n, "unique")?
                .into_iter()
                .map(|u| match u.kind() {
                    Kind::Seq => Ok(u
                        .children()
                        .filter_map(|(_, v)| v.as_str().map(str::to_owned))
                        .collect()),
                    _ => Err(bad("an item of `unique` is not a list")),
                })
                .collect::<Result<_>>()?,
        },
        Some("leaf-list") => SKind::LeafList {
            ty: ty()?,
            user_ordered,
            yang_1_1: flag(n, "repeats")?,
            min,
            max,
            defaults: Vec::new(),
        },
        Some("leaf") => SKind::Leaf {
            ty: ty()?,
            default: None,
            mandatory: flag(n, "mandatory")?,
        },
        Some("choice") => SKind::Choice {
            default: None,
            mandatory: flag(n, "mandatory")?,
        },
        Some("case") => SKind::Case,
        Some("anydata") => SKind::Anydata,
        Some(o) => return Err(bad(format!("`{o}` is not a kind of node"))),
        None => return Err(bad(format!("the node `{name}` has no `kind`"))),
    };
    let children = items(n, "children")?
        .into_iter()
        .map(|c| node_from(c, Some(&module)))
        .collect::<Result<_>>()?;
    Ok(SNode {
        name: name.to_owned(),
        config: match text(n, "config")? {
            None | Some("true") => true,
            Some("false") => false,
            Some(o) => return Err(bad(format!("`config: {o}` is not `true` or `false`"))),
        },
        own_config: None,
        when: flag(n, "when")?,
        module,
        kind,
        children,
        must: 0,
        whens: Vec::new(),
        musts: Vec::new(),
        description: None,
        status: super::Status::Current,
    })
}

impl SchemaSet {
    /// The subset of the subscription pattern `pattern`: the nodes that the pattern can match
    /// with all the nodes below them, and the nodes on the way from the root to them.
    ///
    /// A node on the way has its name, its module and its kind. A list on the way has its
    /// keys and its key leaves too. The result is a mapping with the key `nodes`.
    pub fn subset(&self, pattern: &str) -> Result<Node> {
        let pattern = parse_pattern(pattern).map_err(Error::InvalidValue)?;
        let start: States = vec![&pattern];
        let subsetter = Subsetter { set: self };
        let states = (!done(&start)).then_some(start.as_slice());
        let nodes = subsetter.nodes(&self.roots, states, "", &mut Vec::new());
        let mut out = Node::map();
        if !nodes.is_empty() {
            out.insert("nodes", seq(nodes));
        }
        Ok(out)
    }

    /// The schema of a subset. It checks a value as the schema of the subset does
    /// ([`SchemaSet::annotate`], [`SchemaSet::check_path`]). It has no `must`, no `when`
    /// expression, no default and no identity.
    pub fn from_subset(subset: &Node) -> Result<SchemaSet> {
        if !subset.is_mapping() {
            return Err(bad("it is not a mapping"));
        }
        let roots = items(subset, "nodes")?
            .into_iter()
            .map(|n| node_from(n, None))
            .collect::<Result<_>>()?;
        Ok(SchemaSet {
            roots,
            ..SchemaSet::default()
        })
    }
}
