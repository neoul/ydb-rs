//! The data tree as an XPath tree (RFC 7950 §6.4.1) and the YANG functions of
//! RFC 7950 §10, so that `when` and `must` can be evaluated over ydb data.
//!
//! What the tree looks like to an expression:
//! - the root node has the top-level data nodes of all modules as children;
//! - a container, leaf or anydata is one element named after the schema node;
//! - each list entry is one element named after the list, each leaf-list value
//!   one element named after the leaf-list;
//! - the namespace of an element is the name of the module of its schema node;
//! - children come in schema order (a list's entries in their stored order),
//!   which is the document order;
//! - leaves and leaf-lists with a default that have no value exist with the
//!   default, and a non-presence container exists even when it holds no data
//!   (§6.4.1).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use super::data::Issue;
use super::data::{case_present, required_leafref};
use super::types::QName;
use super::{Condition, SKind, SNode, SchemaSet};
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::xpath::{err, Context, Library, Value, XNode, XPathError, Xpath};
use crate::yang::LeafType;

/// What an expression is written against: the module it is in and its prefixes.
pub(crate) struct Scope {
    pub module: String,
    /// prefix → module name
    pub prefixes: HashMap<String, String>,
    /// module name → prefix, for the string value of an identityref (§9.10.3).
    reverse: HashMap<String, String>,
}

impl Scope {
    pub fn of(c: &Condition) -> Scope {
        Scope::new(&c.module, (*c.prefixes).clone())
    }

    pub fn new(module: &str, prefixes: HashMap<String, String>) -> Scope {
        let reverse = prefixes
            .iter()
            .map(|(p, m)| (m.clone(), p.clone()))
            .collect();
        Scope {
            module: module.to_owned(),
            prefixes,
            reverse,
        }
    }
}

/// An `instance-identifier` value with each name qualified by its module
/// (RFC 7951 §6.11): a prefix is a module name, and a name without a prefix
/// is in the module of its parent step. The first step without a prefix is
/// in `leaf_module`, the module of the leaf that holds the value. A key name
/// in a predicate without a prefix is in the module of its list step.
pub(crate) fn qualify_instance_id(value: &str, leaf_module: &str) -> String {
    // Split into steps at each `/` that is not in a predicate or a string.
    let mut steps: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    for c in value.chars() {
        match quote {
            Some(q) => {
                cur.push(c);
                if c == q {
                    quote = None;
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    cur.push(c);
                }
                '[' => {
                    depth += 1;
                    cur.push(c);
                }
                ']' => {
                    depth = depth.saturating_sub(1);
                    cur.push(c);
                }
                '/' if depth == 0 => {
                    steps.push(std::mem::take(&mut cur));
                }
                _ => cur.push(c),
            },
        }
    }
    steps.push(cur);
    let mut parent = leaf_module.to_owned();
    let mut out = String::new();
    for step in steps.iter().filter(|s| !s.is_empty()) {
        let (name, preds) = match step.find('[') {
            Some(i) => (&step[..i], &step[i..]),
            None => (step.as_str(), ""),
        };
        let name = name.trim();
        let (module, local) = match name.split_once(':') {
            Some((m, l)) => (m.to_owned(), l),
            None => (parent.clone(), name),
        };
        out.push('/');
        out.push_str(&module);
        out.push(':');
        out.push_str(local);
        // Qualify a key name in each predicate: `[name = 'v']`.
        let mut rest = preds;
        while let Some(open) = rest.find('[') {
            out.push_str(&rest[..=open]);
            rest = &rest[open + 1..];
            // The end of this predicate, past any quoted string.
            let mut quote: Option<char> = None;
            let mut close = rest.len();
            for (i, c) in rest.char_indices() {
                match quote {
                    Some(q) if c == q => quote = None,
                    Some(_) => {}
                    None if c == '\'' || c == '"' => quote = Some(c),
                    None if c == ']' => {
                        close = i;
                        break;
                    }
                    None => {}
                }
            }
            let (inner, tail) = rest.split_at(close);
            match inner.split_once('=') {
                Some((key, val))
                    if {
                        let key = key.trim();
                        !key.is_empty()
                            && key != "."
                            && key
                                .chars()
                                .all(|c| c.is_alphanumeric() || "-_.:".contains(c))
                    } =>
                {
                    let key = key.trim();
                    if key.contains(':') {
                        out.push_str(key);
                    } else {
                        out.push_str(&module);
                        out.push(':');
                        out.push_str(key);
                    }
                    out.push('=');
                    out.push_str(val);
                }
                _ => out.push_str(inner),
            }
            rest = tail;
        }
        out.push_str(rest);
        parent = module;
    }
    if out.is_empty() {
        value.to_owned()
    } else {
        out
    }
}

/// Everything a node needs to know about its surroundings.
pub(crate) struct Tree<'a> {
    pub set: &'a SchemaSet,
    pub root: &'a Node,
    /// The scope of the expression being evaluated; it changes from one
    /// condition to the next.
    pub scope: RefCell<Rc<Scope>>,
    /// `when` results by node, for the order of evaluation (§7.21.5).
    when_state: RefCell<HashMap<Vec<Seg>, WhenState>>,
    /// The nodes whose `when` is being evaluated, outermost first, with their schema node.
    when_stack: RefCell<Vec<(Vec<Seg>, *const SNode)>>,
    /// Circular dependencies among `when` expressions found while evaluating.
    pub cycles: RefCell<Vec<Issue>>,
    /// For each expression being evaluated, the id of the `when` of an `augment`, `uses`,
    /// `choice` or `case` it is (§7.21.5: the nodes that statement adds are not there).
    removed: RefCell<Vec<Option<usize>>>,
    /// The operation instance being validated, which is not in `root` (§6.4.1).
    overlay: Option<Overlay<'a>>,
    /// Validating the parameters of an operation: state data is required as well.
    pub operation: Cell<bool>,
}

/// Which parameters of an operation (or notification) are validated.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum OpPart {
    Input,
    Output,
    Notification,
}

/// An operation instance added to the data tree for an expression: the node
/// `name` below the node at `parent`, holding its parameters.
struct Overlay<'a> {
    parent: Vec<Seg>,
    name: String,
    node: &'a Node,
    part: OpPart,
}

enum WhenState {
    /// Being evaluated; reaching it again is a cycle.
    Running,
    Done(bool),
}

impl<'a> Tree<'a> {
    /// The same tree with an operation instance below the node at `parent`.
    fn with_overlay(mut self, o: Overlay<'a>) -> Tree<'a> {
        self.overlay = Some(o);
        self
    }

    pub fn new(set: &'a SchemaSet, root: &'a Node, scope: Scope) -> Tree<'a> {
        Tree {
            set,
            root,
            scope: RefCell::new(Rc::new(scope)),
            when_state: RefCell::default(),
            when_stack: RefCell::default(),
            cycles: RefCell::default(),
            removed: RefCell::default(),
            overlay: None,
            operation: Cell::new(false),
        }
    }
}

#[cfg(test)]
thread_local! {
    /// The data nodes made for expressions, to test what a step costs.
    static MADE: Cell<usize> = const { Cell::new(0) };
}

/// Which children of a node are wanted.
#[derive(Clone, Copy)]
enum Want<'w> {
    All,
    /// Those of one name.
    Named(&'w str),
    /// One entry of the list of this name.
    Entry(&'w str, &'w Seg),
}

impl Want<'_> {
    fn takes(&self, name: &str) -> bool {
        match self {
            Want::All => true,
            Want::Named(n) | Want::Entry(n, _) => *n == name,
        }
    }
}

struct Inner<'a> {
    tree: &'a Tree<'a>,
    /// The data, `None` for a node that exists only through a default.
    node: Option<&'a Node>,
    /// `None` for the root node.
    snode: Option<&'a SNode>,
    /// Value of a leaf or leaf-list value that exists through its default.
    default: Option<String>,
    parent: Option<DNode<'a>>,
    /// Where the node is among its siblings: the number of its schema node, then its
    /// place in the list. It does not depend on which siblings are made.
    index: (usize, usize),
    /// Data path of the node.
    segs: Vec<Seg>,
    /// The "dummy" of §7.21.5: same name, no value, no children.
    dummy: bool,
    /// `when` conditions of the `choice` and `case` the node sits under; they
    /// belong to the node (§7.21.5, context is the parent data node).
    inh: Vec<&'a Condition>,
}

/// A node of the data tree as XPath sees it.
#[derive(Clone)]
pub(crate) struct DNode<'a>(Rc<Inner<'a>>);

impl PartialEq for DNode<'_> {
    fn eq(&self, o: &Self) -> bool {
        self.0.segs == o.0.segs
    }
}

impl std::fmt::Debug for DNode<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DNode({})", Path::from_segments(self.0.segs.clone()))
    }
}

fn lookup<'a>(n: &'a Node, s: &SNode) -> Option<&'a Node> {
    n.get(&s.name)
        .or_else(|| n.get(&format!("{}:{}", s.module, s.name)))
}

impl<'a> DNode<'a> {
    pub fn root(tree: &'a Tree<'a>) -> DNode<'a> {
        DNode(Rc::new(Inner {
            tree,
            node: Some(tree.root),
            snode: None,
            default: None,
            parent: None,
            index: (0, 0),
            segs: Vec::new(),
            dummy: false,
            inh: Vec::new(),
        }))
    }

    /// An instance of `s` that does not exist, as the "dummy" of §7.21.5.
    pub fn dummy_child(&self, s: &'a SNode) -> DNode<'a> {
        let mut segs = self.0.segs.clone();
        segs.push(Seg::Key(s.name.clone()));
        DNode(Rc::new(Inner {
            tree: self.0.tree,
            node: None,
            snode: Some(s),
            default: None,
            parent: Some(self.clone()),
            index: (usize::MAX, 0),
            segs,
            dummy: true,
            inh: Vec::new(),
        }))
    }

    /// The same node as the "dummy" of §7.21.5.
    pub fn dummy(&self) -> DNode<'a> {
        let i = &self.0;
        DNode(Rc::new(Inner {
            tree: i.tree,
            node: None,
            snode: i.snode,
            default: None,
            parent: i.parent.clone(),
            index: i.index,
            segs: i.segs.clone(),
            dummy: true,
            inh: i.inh.clone(),
        }))
    }

    /// Data path of the node.
    pub fn path(&self) -> Path {
        Path::from_segments(self.0.segs.clone())
    }

    /// Module of the schema node, `None` for the root.
    pub fn module(&self) -> Option<&'a str> {
        self.0.snode.map(|s| s.module.as_str())
    }

    /// The node at `path`, found by walking down from this one.
    pub fn find(&self, path: &Path) -> Option<DNode<'a>> {
        let target = path.segments();
        let mut cur = self.clone();
        while cur.0.segs.len() < target.len() {
            let len = cur.0.segs.len();
            let name = match &target[len] {
                Seg::Key(k) => k.as_str(),
                _ => return None,
            };
            let mut next = match target.get(len + 1) {
                Some(entry) => cur.select(Want::Entry(name, entry)),
                None => Vec::new(),
            };
            if !next.iter().any(|c| target.starts_with(&c.0.segs)) {
                next = cur.select(Want::Named(name));
            }
            let next = next.into_iter().find(|c| target.starts_with(&c.0.segs))?;
            cur = next;
        }
        (cur.0.segs == target).then_some(cur)
    }

    /// The wanted children (see [`Want`]).
    fn select(&self, want: Want<'_>) -> Vec<DNode<'a>> {
        let i = &self.0;
        if i.dummy {
            return Vec::new();
        }
        let tree: &Tree<'_> = i.tree;
        let schema: &[SNode] = match i.snode {
            None => &tree.set.roots,
            Some(s)
                if matches!(
                    s.kind,
                    SKind::Container { .. } | SKind::List { .. } | SKind::Notification
                ) =>
            {
                &s.children
            }
            // The parameters of an operation are its children (§6.4.1).
            Some(s) if matches!(s.kind, SKind::Rpc | SKind::Action) => {
                let part = tree.overlay.as_ref().map(|o| o.part);
                match s.children.iter().find(|c| {
                    matches!(
                        (&c.kind, part),
                        (SKind::Input, Some(OpPart::Input)) | (SKind::Output, Some(OpPart::Output))
                    )
                }) {
                    Some(io) => &io.children,
                    None => return Vec::new(),
                }
            }
            Some(_) => return Vec::new(),
        };
        let mut out = Vec::new();
        let mut ordinal = 0;
        self.collect(schema, &[], want, &mut ordinal, &mut out);
        if i.snode.is_none() {
            // `rpc` and top-level `notification` instances sit below the root.
            self.collect(&tree.set.ops, &[], want, &mut ordinal, &mut out);
        }
        out
    }

    fn value(&self) -> Option<String> {
        if self.0.dummy {
            return None;
        }
        self.0
            .default
            .clone()
            .or_else(|| self.0.node.and_then(Node::as_str).map(str::to_owned))
    }

    #[allow(clippy::too_many_arguments)]
    fn make(
        &self,
        node: Option<&'a Node>,
        s: &'a SNode,
        default: Option<String>,
        segs: Vec<Seg>,
        inh: &[&'a Condition],
        index: (usize, usize),
        out: &mut Vec<DNode<'a>>,
    ) {
        #[cfg(test)]
        MADE.with(|m| m.set(m.get() + 1));
        out.push(DNode(Rc::new(Inner {
            tree: self.0.tree,
            node,
            snode: Some(s),
            default,
            parent: Some(self.clone()),
            index,
            segs,
            dummy: false,
            inh: inh.to_vec(),
        })));
    }

    /// Make the wanted children that `schema` gives. `ordinal` counts the schema nodes
    /// that are passed, wanted or not.
    fn collect(
        &self,
        schema: &'a [SNode],
        inh: &[&'a Condition],
        want: Want<'_>,
        ordinal: &mut usize,
        out: &mut Vec<DNode<'a>>,
    ) {
        let data = self.0.node;
        let base = &self.0.segs;
        let child_segs = |s: &SNode| {
            let mut v = base.clone();
            v.push(Seg::Key(s.name.clone()));
            v
        };
        for s in schema {
            let at = *ordinal;
            if !matches!(s.kind, SKind::Choice { .. }) {
                *ordinal += 1;
                if !want.takes(&s.name) {
                    continue;
                }
            }
            match &s.kind {
                SKind::Choice { default, .. } => {
                    let any = data.is_some_and(|d| s.children.iter().any(|c| case_present(d, c)));
                    for c in &s.children {
                        let chosen = match data {
                            Some(d) if any => case_present(d, c),
                            _ => default.as_deref() == Some(c.name.as_str()),
                        };
                        if chosen {
                            let mut inh = inh.to_vec();
                            inh.extend(s.whens.iter());
                            inh.extend(c.whens.iter());
                            self.collect(&c.children, &inh, want, ordinal, out);
                        }
                    }
                }
                SKind::Container { presence } => {
                    let c = data.and_then(|d| lookup(d, s));
                    if c.is_some() || !presence {
                        self.make(c, s, None, child_segs(s), inh, (at, 0), out);
                    }
                }
                SKind::Leaf { default, .. } => match data.and_then(|d| lookup(d, s)) {
                    Some(n) => self.make(Some(n), s, None, child_segs(s), inh, (at, 0), out),
                    None => {
                        if let Some(d) = default {
                            self.make(None, s, Some(d.clone()), child_segs(s), inh, (at, 0), out);
                        }
                    }
                },
                SKind::Rpc | SKind::Action | SKind::Notification => {
                    let found = self
                        .0
                        .tree
                        .overlay
                        .as_ref()
                        .filter(|o| o.name == s.name && o.parent == *base)
                        .map(|o| o.node);
                    if let Some(n) = found {
                        self.make(Some(n), s, None, child_segs(s), inh, (at, 0), out);
                    }
                }
                SKind::Anydata => {
                    if let Some(n) = data.and_then(|d| lookup(d, s)) {
                        self.make(Some(n), s, None, child_segs(s), inh, (at, 0), out);
                    }
                }
                SKind::List { .. } => {
                    if let Some(l) = data.and_then(|d| lookup(d, s)) {
                        let mut entry = |pos, seg, e| {
                            let mut segs = child_segs(s);
                            segs.push(seg);
                            self.make(Some(e), s, None, segs, inh, (at, pos), out);
                        };
                        match want {
                            Want::Entry(_, seg) => {
                                if let Some((pos, seg, e)) = l.entry_at(seg) {
                                    entry(pos, seg, e);
                                }
                            }
                            _ => {
                                for (pos, (seg, e)) in l.entries().enumerate() {
                                    entry(pos, seg, e);
                                }
                            }
                        }
                    }
                }
                SKind::LeafList { defaults, .. } => {
                    let l = data.and_then(|d| lookup(d, s));
                    match l.filter(|l| !l.is_empty()) {
                        Some(l) => {
                            for (pos, (seg, v)) in l.entries().enumerate() {
                                let mut segs = child_segs(s);
                                segs.push(seg);
                                self.make(Some(v), s, None, segs, inh, (at, pos), out);
                            }
                        }
                        None => {
                            for (i, d) in defaults.iter().enumerate() {
                                let mut segs = child_segs(s);
                                segs.push(Seg::Index(i));
                                self.make(None, s, Some(d.clone()), segs, inh, (at, i), out);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Do the `when`s of the node and of its `choice`/`case`s hold? Remembered per node.
    fn when_holds(&self, s: &'a SNode) -> bool {
        let t = self.0.tree;
        let key = &self.0.segs;
        match t.when_state.borrow().get(key) {
            Some(WhenState::Done(b)) => return *b,
            Some(WhenState::Running) => {
                self.report_cycle();
                return true;
            }
            None => {}
        }
        // Another instance of the same schema node while its `when` is evaluated: §7.21.5
        // replaces all instances of the node by the dummy, so they are not looked at.
        let sp: *const SNode = s;
        if t.when_stack
            .borrow()
            .iter()
            .any(|(k, p)| *p == sp && k != key)
        {
            return true;
        }
        t.when_state
            .borrow_mut()
            .insert(key.clone(), WhenState::Running);
        t.when_stack.borrow_mut().push((key.clone(), sp));
        let mut ok = true;
        for c in self.0.inh.iter().copied().chain(s.whens.iter()) {
            let ctx = match (c.on_parent, self.parent()) {
                (true, Some(p)) => p,
                _ => self.dummy(),
            };
            // An expression that cannot be evaluated is reported by `v_xpath`.
            if t.set.holds(t, c, &ctx) == Ok(false) {
                ok = false;
                break;
            }
        }
        t.when_stack.borrow_mut().pop();
        t.when_state
            .borrow_mut()
            .insert(key.clone(), WhenState::Done(ok));
        ok
    }

    fn report_cycle(&self) {
        let t = self.0.tree;
        let stack = t.when_stack.borrow();
        let from = stack
            .iter()
            .position(|(k, _)| *k == self.0.segs)
            .unwrap_or(0);
        let mut names: Vec<String> = stack[from..]
            .iter()
            .map(|(k, _)| Path::from_segments(k.clone()).to_string())
            .collect();
        names.push(self.path().to_string());
        let message = format!(
            "`when` expressions depend on each other circularly: {} (RFC 7950 §7.21.5)",
            names.join(" -> ")
        );
        let issue = Issue::new(self.path(), "operation-failed", message);
        let mut c = t.cycles.borrow_mut();
        if !c
            .iter()
            .any(|x| x.path == issue.path && x.message == issue.message)
        {
            c.push(issue);
        }
    }

    /// The leaf type, when this node is a leaf or a leaf-list value.
    fn leaf_type(&self) -> Option<&'a super::types::Type> {
        match &self.0.snode?.kind {
            SKind::Leaf { ty, .. } | SKind::LeafList { ty, .. } => Some(ty),
            _ => None,
        }
    }
}

impl XNode for DNode<'_> {
    fn parent(&self) -> Option<Self> {
        self.0.parent.clone()
    }

    /// A node whose `when` is false, or that sits below one, does not exist for an
    /// expression (§7.21.5). A `when` that an expression reaches is evaluated first,
    /// when it is reached; reaching one that is being evaluated is a circular
    /// dependency, which is reported and does not hide the node.
    fn visible(&self) -> bool {
        let i = &self.0;
        let Some(s) = i.snode else {
            return true;
        };
        if i.dummy {
            return true;
        }
        if let Some(Some(id)) = i.tree.removed.borrow().last().copied() {
            if i.inh
                .iter()
                .copied()
                .chain(s.whens.iter())
                .any(|c| c.id == id)
            {
                return false;
            }
        }
        if let Some(p) = &i.parent {
            if !p.visible() {
                return false;
            }
        }
        if s.whens.is_empty() && i.inh.is_empty() {
            return true;
        }
        self.when_holds(s)
    }

    fn children(&self) -> Vec<Self> {
        self.select(Want::All)
    }

    fn children_named(&self, local: &str) -> Vec<Self> {
        self.select(Want::Named(local))
    }

    fn name(&self) -> Option<(String, String)> {
        self.0.snode.map(|s| (s.module.clone(), s.name.clone()))
    }

    fn string_value(&self) -> String {
        if self.0.dummy {
            return String::new();
        }
        if let Some(ty) = self.leaf_type() {
            let v = self.value().unwrap_or_default();
            // §9.10.3: an identityref is its qualified name, with the prefix the
            // expression's module gave the identity's module.
            if ty.base == LeafType::Identityref {
                let t = self.0.tree;
                if let Some((m, n)) = t.set.identity(&v, &ty.module) {
                    let sc = t.scope.borrow();
                    let p = sc.reverse.get(&m).unwrap_or(&m);
                    return format!("{p}:{n}");
                }
            }
            return v;
        }
        self.children().iter().map(XNode::string_value).collect()
    }

    fn order(&self) -> Vec<usize> {
        let mut o = self.0.parent.as_ref().map(XNode::order).unwrap_or_default();
        if self.0.parent.is_some() {
            o.extend([self.0.index.0, self.0.index.1]);
        }
        o
    }
}

// --- the functions of RFC 7950 §10 -------------------------------------------

/// `current()`, `re-match()`, `deref()`, `derived-from()`,
/// `derived-from-or-self()`, `enum-value()` and `bit-is-set()`.
pub(crate) struct YangLib<'a, 's> {
    pub set: &'a SchemaSet,
    pub scope: &'s Scope,
}

fn arity(name: &str, got: usize, want: usize) -> Result<(), XPathError> {
    if got == want {
        Ok(())
    } else {
        err(format!("{name}() takes {want} argument(s), got {got}"))
    }
}

fn first<'v, 'a>(name: &str, v: &'v Value<DNode<'a>>) -> Result<Option<&'v DNode<'a>>, XPathError> {
    match v {
        Value::NodeSet(n) => Ok(n.first()),
        _ => err(format!("{name}() needs a node-set")),
    }
}

impl<'a> YangLib<'a, '_> {
    /// An identity named in an expression (§10.4): `prefix:name` through the
    /// module's imports, `name` in the module itself.
    fn identity(&self, text: &str) -> Result<QName, XPathError> {
        let (module, local) = match text.split_once(':') {
            Some((p, l)) => match self.scope.prefixes.get(p) {
                Some(m) => (m.clone(), l),
                None => return err(format!("prefix `{p}` is not declared")),
            },
            None => (self.scope.module.clone(), text),
        };
        let q = (module, local.to_owned());
        if self.set.identities.contains_key(&q) {
            Ok(q)
        } else {
            err(format!("identity `{text}` is not defined"))
        }
    }

    fn derived(
        &self,
        name: &str,
        args: &[Value<DNode<'a>>],
        or_self: bool,
    ) -> Result<Value<DNode<'a>>, XPathError> {
        arity(name, args.len(), 2)?;
        let base = self.identity(&args[1].to_str())?;
        let Value::NodeSet(nodes) = &args[0] else {
            return err(format!("{name}() needs a node-set"));
        };
        for n in nodes {
            let Some(ty) = n.leaf_type() else { continue };
            if ty.base != LeafType::Identityref {
                continue;
            }
            let v = n.value().unwrap_or_default();
            if let Some(id) = self.set.identity(&v, &ty.module) {
                if (or_self && id == base) || self.set.derived(&id, &base, 0) {
                    return Ok(Value::Bool(true));
                }
            }
        }
        Ok(Value::Bool(false))
    }

    /// The nodes a leafref or instance-identifier leaf refers to (§10.3).
    fn deref(
        &self,
        n: &DNode<'a>,
        ctx: &Context<'_, DNode<'a>>,
    ) -> Result<Vec<DNode<'a>>, XPathError> {
        let Some(ty) = n.leaf_type() else {
            return Ok(Vec::new());
        };
        let value = n.value().unwrap_or_default();
        match ty.base {
            LeafType::Leafref => {
                // The prefixes are those of the module the path is written in (§6.4.1).
                let Some(path) = ty.path_expr.as_deref() else {
                    return Ok(Vec::new());
                };
                let resolve = |p: &str| path.prefixes.get(p).cloned();
                let mut cx = Context::new(n.clone(), &resolve);
                cx.default_ns = n.module().map(str::to_owned);
                cx.library = ctx.library;
                match path.expr.evaluate(&cx)? {
                    Value::NodeSet(ns) => Ok(ns
                        .into_iter()
                        .filter(|t| t.value().as_deref() == Some(value.as_str()))
                        .collect()),
                    _ => Ok(Vec::new()),
                }
            }
            LeafType::InstanceIdentifier => {
                // The value is a path of node names and key predicates, which
                // is XPath; its prefixes are module names.
                let by_module = |p: &str| Some(p.to_owned());
                let mut cx = Context::new(DNode::root(n.0.tree), &by_module);
                cx.library = ctx.library;
                let qualified = qualify_instance_id(&value, n.module().unwrap_or_default());
                match Xpath::parse(&qualified).and_then(|x| x.evaluate(&cx)) {
                    Ok(Value::NodeSet(ns)) => Ok(ns),
                    _ => Ok(Vec::new()),
                }
            }
            _ => Ok(Vec::new()),
        }
    }
}

impl<'a> Library<DNode<'a>> for YangLib<'a, '_> {
    fn call(
        &self,
        name: &str,
        args: &[Value<DNode<'a>>],
        ctx: &Context<'_, DNode<'a>>,
    ) -> Option<Result<Value<DNode<'a>>, XPathError>> {
        let r = (|| -> Result<Value<DNode<'a>>, XPathError> {
            match name {
                "current" => {
                    arity(name, args.len(), 0)?;
                    Ok(Value::NodeSet(vec![ctx.current.clone()]))
                }
                "re-match" => {
                    arity(name, args.len(), 2)?;
                    let src = args[1].to_str();
                    let re = regex::RegexBuilder::new(&super::types::xsd_to_regex(&src))
                        .size_limit(64 << 20)
                        .build()
                        .map_err(|e| XPathError(format!("re-match(): pattern `{src}`: {e}")))?;
                    Ok(Value::Bool(re.is_match(&args[0].to_str())))
                }
                "deref" => {
                    arity(name, args.len(), 1)?;
                    Ok(Value::NodeSet(match first(name, &args[0])? {
                        Some(n) => self.deref(n, ctx)?,
                        None => Vec::new(),
                    }))
                }
                "derived-from" => self.derived(name, args, false),
                "derived-from-or-self" => self.derived(name, args, true),
                "enum-value" => {
                    arity(name, args.len(), 1)?;
                    let v = first(name, &args[0])?
                        .and_then(|n| {
                            let ty = n.leaf_type().filter(|t| t.base == LeafType::Enumeration)?;
                            let val = n.value()?;
                            let i = ty.enums.as_ref()?.iter().position(|e| *e == val)?;
                            ty.enum_values.get(i).copied()
                        })
                        .map_or(f64::NAN, |v| v as f64);
                    Ok(Value::Num(v))
                }
                "bit-is-set" => {
                    arity(name, args.len(), 2)?;
                    let bit = args[1].to_str();
                    let set = first(name, &args[0])?
                        .filter(|n| n.leaf_type().is_some_and(|t| t.base == LeafType::Bits))
                        .and_then(DNode::value)
                        .is_some_and(|v| v.split_whitespace().any(|b| b == bit));
                    Ok(Value::Bool(set))
                }
                _ => Err(XPathError(String::new())),
            }
        })();
        match r {
            Err(XPathError(m)) if m.is_empty() => None,
            other => Some(other),
        }
    }
}

// --- public entry point --------------------------------------------------------

/// The result of [`SchemaSet::xpath`].
#[derive(Clone, Debug, PartialEq)]
pub enum XValue {
    /// Data paths of the selected nodes, in document order.
    Nodes(Vec<Path>),
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A string.
    String(String),
}

impl SchemaSet {
    /// Evaluate an XPath 1.0 expression over `data`, as the YANG statement it
    /// would be written in does (RFC 7950 §6.4.1): `module` is the module the
    /// expression is written in (its imports give the prefixes, and unprefixed
    /// names belong to the module of the context node), and the context node is
    /// the one at `at` (`Path::root()` for the root node).
    ///
    /// All 7 functions of RFC 7950 §10 are available. Fails if the expression
    /// does not parse, uses an unknown function or prefix, or `at` or `module`
    /// does not exist.
    pub fn xpath(&self, data: &Node, at: &Path, module: &str, expr: &str) -> crate::Result<XValue> {
        let scope = self
            .scope_for(module)
            .ok_or_else(|| crate::Error::NotFound(format!("module `{module}` is not loaded")))?;
        let x = Xpath::parse(expr).map_err(|e| crate::Error::InvalidPath(e.to_string()))?;
        let tree = Tree::new(self, data, scope);
        let root = DNode::root(&tree);
        let node = root.find(at).ok_or_else(|| {
            crate::Error::PathMismatch(format!("`{at}` is not a node of the data"))
        })?;
        let v = self
            .eval_in(&tree, &node, &x)
            .map_err(|e| crate::Error::InvalidPath(e.to_string()))?;
        Ok(match v {
            Value::NodeSet(n) => XValue::Nodes(n.iter().map(DNode::path).collect()),
            Value::Bool(b) => XValue::Bool(b),
            Value::Num(n) => XValue::Number(n),
            Value::Str(s) => XValue::String(s),
        })
    }

    /// The prefixes of `module`: its imports and its own prefix.
    pub(crate) fn scope_for(&self, module: &str) -> Option<Scope> {
        let src = self.sources.get(module)?;
        let mut prefixes = HashMap::new();
        for i in src.stmt.subs_with("import") {
            if let Some(p) = i.sub_arg("prefix") {
                prefixes.insert(p.to_owned(), i.arg().to_owned());
            }
        }
        if let Some(p) = src.stmt.sub_arg("prefix") {
            prefixes.insert(p.to_owned(), module.to_owned());
        }
        Some(Scope::new(module, prefixes))
    }

    /// Evaluate `x` with `node` as context, in the scope the tree currently has.
    pub(crate) fn eval_in<'a>(
        &'a self,
        tree: &Tree<'a>,
        node: &DNode<'a>,
        x: &Xpath,
    ) -> Result<Value<DNode<'a>>, XPathError> {
        let scope = tree.scope.borrow().clone();
        let lib = YangLib {
            set: self,
            scope: &scope,
        };
        let resolve = |p: &str| scope.prefixes.get(p).cloned();
        let mut ctx = Context::new(node.clone(), &resolve);
        ctx.default_ns = Some(node.module().unwrap_or(&scope.module).to_owned());
        ctx.library = Some(&lib);
        x.evaluate(&ctx)
    }

    /// Does `c` hold, evaluated at `ctx`?
    pub(crate) fn holds<'a>(
        &'a self,
        tree: &Tree<'a>,
        c: &Condition,
        ctx: &DNode<'a>,
    ) -> Result<bool, String> {
        self.eval_condition(tree, c, ctx).map(|v| v.to_bool())
    }

    /// Evaluate `c` at `ctx`, in the scope of the module it is written in.
    fn eval_condition<'a>(
        &'a self,
        tree: &Tree<'a>,
        c: &Condition,
        ctx: &DNode<'a>,
    ) -> Result<Value<DNode<'a>>, String> {
        // Evaluating can reach a `when` that is evaluated on the way, which sets its
        // own scope: put the caller's back afterwards.
        let saved = tree.scope.borrow().clone();
        *tree.scope.borrow_mut() = Rc::new(Scope::of(c));
        tree.removed.borrow_mut().push(c.on_parent.then_some(c.id));
        let r = self.eval_in(tree, ctx, &c.expr).map_err(|e| e.to_string());
        tree.removed.borrow_mut().pop();
        *tree.scope.borrow_mut() = saved;
        r
    }

    /// The values of the nodes that the leafref `path` `c` selects from the leaf `leaf`
    /// (RFC 7950 §9.9.2: the leaf is the context node).
    fn leafref_targets<'a>(
        &'a self,
        tree: &Tree<'a>,
        c: &Condition,
        leaf: &DNode<'a>,
    ) -> Result<Vec<String>, String> {
        match self.eval_condition(tree, c, leaf)? {
            Value::NodeSet(nodes) => Ok(nodes.iter().filter_map(DNode::value).collect()),
            _ => Err("the path does not select nodes".to_owned()),
        }
    }

    /// Check the `when` and `must` of every node of the accessible tree below `node`
    /// (RFC 7950 §8.1, §6.4.1). Data under a false `when` is an error (§7.21.5), and
    /// every `must` must be true (§7.5.3).
    ///
    /// Nodes that exist only through a default (a leaf or leaf-list value with a
    /// `default`, a non-presence container with no data) are in the accessible tree
    /// (§6.4.1), so their `must` is checked too. They are not data, so a false `when`
    /// on them is not an error: such a node and everything below it does not exist,
    /// and is skipped. A message from such a node says so.
    pub(crate) fn v_xpath<'a>(&'a self, tree: &Tree<'a>, node: &DNode<'a>, out: &mut Vec<Issue>) {
        for child in node.children() {
            let Some(s) = child.0.snode else {
                continue;
            };
            let implicit = child.0.node.is_none();
            let path = child.path();
            let note = if implicit {
                " (exists through a default)"
            } else {
                ""
            };
            let mut issue = |tag, app_tag: Option<&str>, m: String| {
                let mut i = Issue::new(path.clone(), tag, format!("{m}{note}"));
                i.error_app_tag = app_tag.map(str::to_owned);
                out.push(i)
            };
            let mut absent = false;
            for c in child.0.inh.iter().copied().chain(s.whens.iter()) {
                // §7.21.5: the context is the node itself as a dummy, or its parent.
                let ctx = match (c.on_parent, child.parent()) {
                    (true, Some(p)) => p,
                    _ => child.dummy(),
                };
                match self.holds(tree, c, &ctx) {
                    Ok(true) => {}
                    Ok(false) if implicit => absent = true,
                    Ok(false) => {
                        let m = format!("`when {}` is false, the node must not exist", c.source);
                        issue("unknown-element", None, m)
                    }
                    Err(_) if implicit => absent = true,
                    Err(e) => {
                        let m = format!("`when {}` cannot be evaluated: {e}", c.source);
                        issue("operation-failed", None, m)
                    }
                }
            }
            if absent {
                continue;
            }
            for c in &s.musts {
                match self.holds(tree, c, &child) {
                    Ok(true) => {}
                    Ok(false) => {
                        let m = match &c.message {
                            Some(m) => m.clone(),
                            None => format!("`must {}` is false", c.source),
                        };
                        let app_tag = c.app_tag.as_deref().unwrap_or("must-violation");
                        issue("operation-failed", Some(app_tag), m)
                    }
                    Err(e) => {
                        let m = format!("`must {}` cannot be evaluated: {e}", c.source);
                        issue("operation-failed", None, m)
                    }
                }
            }
            // §9.9.3: the instance a leafref names must exist. A value that exists
            // only through a default is not checked.
            let leafref = child.leaf_type().and_then(required_leafref);
            if let (false, Some(c)) = (implicit, leafref.and_then(|t| t.path_expr.as_deref())) {
                let value = child.value().unwrap_or_default();
                match self.leafref_targets(tree, c, &child) {
                    Ok(values) if values.contains(&value) => {}
                    Ok(_) => {
                        let m = format!("leafref `{value}` has no target at {}", c.source);
                        issue("data-missing", Some("instance-required"), m)
                    }
                    Err(e) => {
                        let m = format!("leafref path `{}` cannot be evaluated: {e}", c.source);
                        issue("operation-failed", None, m)
                    }
                }
            }
            // §9.13: the node an instance-identifier names must exist, if
            // `require-instance` is true (§9.9.3).
            let iid = child
                .leaf_type()
                .filter(|t| t.base == LeafType::InstanceIdentifier && t.require_instance);
            if let (false, Some(_)) = (implicit, iid) {
                let value = child.value().unwrap_or_default();
                match self.instance_targets(tree, &child, &value) {
                    Ok(0) => {
                        let m = format!("instance-identifier `{value}` has no target");
                        issue("data-missing", Some("instance-required"), m)
                    }
                    Ok(_) => {}
                    // The form is checked when the value is written, so this is a
                    // prefix that is not a module name.
                    Err(e) => {
                        let m = format!("instance-identifier `{value}` cannot be evaluated: {e}");
                        issue("invalid-value", None, m)
                    }
                }
            }
            self.v_xpath(tree, &child, out);
        }
    }

    /// The number of nodes that the instance-identifier `value` of `leaf` names. The
    /// context node is the root (RFC 7950 §9.13). A prefix is a module name, and a
    /// step without a prefix is in the module of its parent step (RFC 7951 §6.11).
    fn instance_targets<'a>(
        &'a self,
        tree: &Tree<'a>,
        leaf: &DNode<'a>,
        value: &str,
    ) -> Result<usize, String> {
        let module = leaf.module().unwrap_or_default();
        let qualified = qualify_instance_id(value, module);
        let x = Xpath::parse(&qualified).map_err(|e| e.to_string())?;
        let module = module.to_owned();
        let names = self
            .modules()
            .iter()
            .map(|m| (m.name.clone(), m.name.clone()))
            .collect();
        let saved = tree.scope.borrow().clone();
        *tree.scope.borrow_mut() = Rc::new(Scope::new(&module, names));
        let r = self.eval_in(tree, &DNode::root(leaf.0.tree), &x);
        *tree.scope.borrow_mut() = saved;
        match r.map_err(|e| e.to_string())? {
            Value::NodeSet(nodes) => Ok(nodes.len()),
            _ => Err("the value does not select nodes".to_owned()),
        }
    }

    /// Is the absent node `s` below the node at `parent_path` exempt from
    /// `mandatory`, `min-elements` and `choice` checks because it or an
    /// ancestor has a `when` that is false (§8.1)? `chain` holds the `when`s of
    /// the choices and cases between `s` and that node. A condition that cannot
    /// be evaluated does not exempt.
    pub(crate) fn exempt<'a>(
        &'a self,
        tree: &Tree<'a>,
        parent_path: &Path,
        s: &'a SNode,
        chain: &[&'a Condition],
    ) -> bool {
        let Some(parent) = DNode::root(tree).find(parent_path) else {
            return false;
        };
        let dummy = parent.dummy_child(s);
        for c in chain.iter().copied().chain(s.whens.iter()) {
            let ctx = if c.on_parent { &parent } else { &dummy };
            if self.holds(tree, c, ctx) == Ok(false) {
                return true;
            }
        }
        let mut cur = Some(parent);
        while let Some(a) = cur {
            if let Some(sn) = a.0.snode {
                for c in a.0.inh.iter().copied().chain(sn.whens.iter()) {
                    let ctx = if c.on_parent {
                        a.parent()
                    } else {
                        Some(a.dummy())
                    };
                    if let Some(ctx) = ctx {
                        if self.holds(tree, c, &ctx) == Ok(false) {
                            return true;
                        }
                    }
                }
            }
            cur = a.parent();
        }
        false
    }
}

// -- operations and notifications ---------------------------------------------------

impl SchemaSet {
    /// Check the input parameters of an `rpc` or `action` invocation (RFC 7950 §8.1):
    /// types, `mandatory`, `min-elements`, choices, and the `when` and `must` of the
    /// parameters and of the `input` statement. `data` is the data tree the operation
    /// is invoked in (what XPath reads, §6.4.1); `op` is the path of the operation,
    /// below the list entry or container it belongs to for an `action`; `input` holds
    /// the parameters. Fails when `op` is no `rpc` or `action` of the schema, or the
    /// node an action belongs to is not in `data` (§7.15).
    pub fn validate_input(
        &self,
        data: &Node,
        op: &Path,
        input: &Node,
        strict: bool,
    ) -> crate::Result<Vec<Issue>> {
        self.validate_operation(data, op, OpPart::Input, input, strict)
    }

    /// As [`SchemaSet::validate_input`], for the output parameters of the reply.
    pub fn validate_output(
        &self,
        data: &Node,
        op: &Path,
        output: &Node,
        strict: bool,
    ) -> crate::Result<Vec<Issue>> {
        self.validate_operation(data, op, OpPart::Output, output, strict)
    }

    /// As [`SchemaSet::validate_input`], for the content of a `notification` (`path` is
    /// the notification, below the node it is defined in if it is not top level).
    pub fn validate_notification(
        &self,
        data: &Node,
        path: &Path,
        content: &Node,
        strict: bool,
    ) -> crate::Result<Vec<Issue>> {
        self.validate_operation(data, path, OpPart::Notification, content, strict)
    }

    /// The `rpc`, `action` or `notification` called `name` below `parent`.
    fn operation(&self, parent: &Path, name: &str, part: OpPart) -> Option<&SNode> {
        let fits = |s: &&SNode| {
            s.name == name
                && match part {
                    OpPart::Notification => matches!(s.kind, SKind::Notification),
                    _ => matches!(s.kind, SKind::Rpc | SKind::Action),
                }
        };
        if parent.segments().is_empty() {
            return self.ops.iter().find(fits);
        }
        match self.find(parent)? {
            super::Found::Node(n) | super::Found::Entry(n) => n.children.iter().find(fits),
            _ => None,
        }
    }

    /// The data tree with the operation instance in it, the schema node of the operation
    /// and the path of the node it belongs to.
    fn operation_tree<'a>(
        &'a self,
        data: &'a Node,
        op: &Path,
        part: OpPart,
        params: &'a Node,
    ) -> crate::Result<(&'a SNode, Path, Tree<'a>)> {
        let what = if part == OpPart::Notification {
            "a notification"
        } else {
            "an rpc or action"
        };
        let parent = op.parent();
        let name = match op.last() {
            Some(Seg::Key(k)) => k.rsplit(':').next().unwrap_or(k).to_owned(),
            _ => return Err(crate::Error::InvalidPath(format!("`{op}` is not {what}"))),
        };
        let s = self
            .operation(&parent, &name, part)
            .ok_or_else(|| crate::Error::NotFound(format!("`{op}` is not {what} of the schema")))?;
        let new = || Tree::new(self, data, Scope::new("", Default::default()));
        // Where the operation belongs: it must exist in the data (§7.15, §6.4.1).
        let parent_segs = {
            let t = new();
            let r = DNode::root(&t);
            match r.find(&parent) {
                Some(p) => p.0.segs.clone(),
                None => {
                    return Err(crate::Error::NotFound(format!(
                        "`{parent}` is not in the data tree"
                    )))
                }
            }
        };
        let tree = new().with_overlay(Overlay {
            parent: parent_segs,
            name: s.name.clone(),
            node: params,
            part,
        });
        tree.operation.set(true);
        Ok((s, parent, tree))
    }

    /// The default values that `params` does not have (RFC 7950 §7.6.1, §7.7.2, §7.14):
    /// the path below the operation and the value. `params` must be valid.
    pub(crate) fn operation_defaults(
        &self,
        data: &Node,
        op: &Path,
        part: OpPart,
        params: &Node,
    ) -> crate::Result<Vec<(Vec<Seg>, String)>> {
        fn walk(node: &DNode<'_>, below: usize, out: &mut Vec<(Vec<Seg>, String)>) {
            // what a false `when` hides has no default (§7.6.1)
            for child in node.children().into_iter().filter(XNode::visible) {
                match (child.0.node, &child.0.default) {
                    (None, Some(d)) => out.push((child.0.segs[below..].to_vec(), d.clone())),
                    _ => walk(&child, below, out),
                }
            }
        }
        let (s, parent, tree) = self.operation_tree(data, op, part, params)?;
        let root = DNode::root(&tree);
        let mut out = Vec::new();
        if let Some(node) = root.find(&parent).and_then(|p| {
            p.children()
                .into_iter()
                .find(|c| c.0.snode.is_some_and(|x| std::ptr::eq(x, s)))
        }) {
            walk(&node, node.0.segs.len(), &mut out);
        }
        Ok(out)
    }

    fn validate_operation(
        &self,
        data: &Node,
        op: &Path,
        part: OpPart,
        params: &Node,
        strict: bool,
    ) -> crate::Result<Vec<Issue>> {
        let (s, parent, tree) = self.operation_tree(data, op, part, params)?;
        let io = match part {
            OpPart::Input => s.children.iter().find(|c| matches!(c.kind, SKind::Input)),
            OpPart::Output => s.children.iter().find(|c| matches!(c.kind, SKind::Output)),
            OpPart::Notification => None,
        };
        let schema: &[SNode] = io.map_or(&s.children, |io| &io.children);
        let mut out = Vec::new();
        let mut path = op.clone();
        self.v_children(params, schema, &mut path, strict, &tree, true, &mut out);
        // `when` and `must` of the parameters, then the `must` of the statement(s) with
        // the operation as context node (§7.5.3).
        let root = DNode::root(&tree);
        let Some(node) = root.find(&parent).and_then(|p| {
            p.children()
                .into_iter()
                .find(|c| c.0.snode.is_some_and(|x| std::ptr::eq(x, s)))
        }) else {
            return Ok(out);
        };
        for c in io.iter().flat_map(|i| i.musts.iter()).chain(&s.musts) {
            match self.holds(&tree, c, &node) {
                Ok(true) => {}
                Ok(false) => {
                    let m = match &c.message {
                        Some(m) => m.clone(),
                        None => format!("`must {}` is false", c.source),
                    };
                    let app_tag = c.app_tag.as_deref().unwrap_or("must-violation");
                    out.push(Issue::new(op.clone(), "operation-failed", m).app_tag(app_tag))
                }
                Err(e) => {
                    let m = format!("`must {}` cannot be evaluated: {e}", c.source);
                    out.push(Issue::new(op.clone(), "operation-failed", m))
                }
            }
        }
        self.v_xpath(&tree, &node, &mut out);
        out.extend(tree.cycles.take());
        Ok(out)
    }
}

// -- what a modification must clean up (RFC 7950 §8.2) ------------------------------

impl SchemaSet {
    /// The data nodes whose `when` is false: the node itself, not what is below it
    /// (which goes with it, §7.21.5). Order is document order. A `when` that cannot be
    /// evaluated does not count.
    pub fn nodes_with_false_when(&self, root: &Node) -> Vec<Path> {
        let tree = Tree::new(self, root, Scope::new("", Default::default()));
        let mut out = Vec::new();
        self.false_whens(&tree, &DNode::root(&tree), &mut out);
        out
    }

    fn false_whens<'a>(&'a self, tree: &Tree<'a>, node: &DNode<'a>, out: &mut Vec<Path>) {
        for child in node.children() {
            let (Some(_), Some(s)) = (child.0.node, child.0.snode) else {
                continue;
            };
            let false_when = child.0.inh.iter().copied().chain(s.whens.iter()).any(|c| {
                let ctx = match (c.on_parent, child.parent()) {
                    (true, Some(p)) => p,
                    _ => child.dummy(),
                };
                self.holds(tree, c, &ctx) == Ok(false)
            });
            if false_when {
                out.push(child.path());
            } else {
                self.false_whens(tree, &child, out);
            }
        }
    }
}

#[cfg(test)]
mod step_cost_tests {
    use super::*;

    const MODULE: &str = "module q { yang-version 1.1; namespace urn:q; prefix q;
      rpc ping { input { leaf a { type string; } leaf b { type string; } } }
      container c {
        leaf limit { type uint32; }
        leaf-list tag { type string; default x; default y; }
        choice how { leaf one { type string; } leaf two { type string; } }
        list port { key name; leaf name { type string; }
          leaf mtu { type uint32; must \". <= /c/limit\"; } }
        list pair { key \"a b\"; leaf a { type string; } leaf b { type string; } }
        container opt { presence p; }
        leaf last { type string; }
      } }";

    fn set() -> std::sync::Arc<SchemaSet> {
        let d = std::env::temp_dir().join(format!(
            "ydb-step-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("q.yang"), MODULE).unwrap();
        let mut s = SchemaSet::new();
        s.load_file(d.join("q.yang")).unwrap();
        std::fs::remove_dir_all(d).unwrap();
        std::sync::Arc::new(s)
    }

    fn data(set: &std::sync::Arc<SchemaSet>, ports: usize) -> crate::Ydb {
        let mut db = crate::Ydb::new("d");
        db.share_schema(set.clone());
        let items: Vec<String> = (0..ports)
            .map(|i| format!("{{name: p{i}, mtu: 1}}"))
            .collect();
        db.write(&format!(
            "c: {{limit: 9, two: t, last: z, opt: {{}}, port: [{}], pair: [{{a: x, b: y}}]}}",
            items.join(", ")
        ))
        .unwrap();
        db
    }

    fn all<'a>(n: &DNode<'a>, out: &mut Vec<DNode<'a>>) {
        for c in n.children() {
            out.push(c.clone());
            all(&c, out);
        }
    }

    /// A step by name and `find` give the same nodes, with the same document order, as
    /// the listing of all children.
    #[test]
    fn a_step_by_name_and_find_agree_with_the_full_listing() {
        let set = set();
        let db = data(&set, 3);
        let tree = Tree::new(&set, db.root(), Scope::new("q", Default::default()));
        let root = DNode::root(&tree);
        let mut nodes = vec![root.clone()];
        all(&root, &mut nodes);
        for n in &nodes {
            let full = n.children();
            let mut names: Vec<String> =
                full.iter().filter_map(|c| c.name()).map(|x| x.1).collect();
            names.push("nothing".into());
            for name in names {
                let by_name: Vec<_> = n
                    .children_named(&name)
                    .iter()
                    .map(|c| (c.path(), c.order()))
                    .collect();
                let filtered: Vec<_> = full
                    .iter()
                    .filter(|c| c.name().is_some_and(|x| x.1 == name))
                    .map(|c| (c.path(), c.order()))
                    .collect();
                assert_eq!(by_name, filtered, "{} {name}", n.path());
            }
            let found = root.find(&n.path()).expect("a node of the tree");
            assert_eq!(found.order(), n.order(), "{}", n.path());
            assert_eq!(found.path(), n.path());
        }
        // document order is the order of the listing
        let orders: Vec<_> = nodes.iter().map(XNode::order).collect();
        assert!(orders.windows(2).all(|w| w[0] < w[1]), "{orders:?}");
        for missing in [
            "/c/port[name=p9]",
            "/c/nothing",
            "/c/one",
            "/c/port[name=p1]/x",
        ] {
            assert!(
                root.find(&Path::parse(missing).unwrap()).is_none(),
                "{missing}"
            );
        }
    }

    fn made(f: impl FnOnce()) -> usize {
        MADE.with(|m| m.set(0));
        f();
        MADE.with(Cell::get)
    }

    /// The nodes made for a check grow with the size of a list, not with its square, and
    /// `find` of one entry does not make the others.
    #[test]
    fn a_path_above_a_list_does_not_make_all_its_entries() {
        let set = set();
        let (small, big) = (data(&set, 100), data(&set, 400));
        let count = |db: &crate::Ydb| made(|| assert!(db.validate().is_empty()));
        let (a, b) = (count(&small), count(&big));
        assert!(b < a * 6, "{a} nodes for 100 entries, {b} for 400");
        let tree = Tree::new(&set, big.root(), Scope::new("q", Default::default()));
        let n = made(|| {
            let p = Path::parse("/c/port[name=p399]").unwrap();
            assert!(DNode::root(&tree).find(&p).is_some());
        });
        assert!(n <= 3, "{n} nodes to find one entry");
    }
}
