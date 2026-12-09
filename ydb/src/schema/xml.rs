//! XML encoding of YANG data (RFC 7950 §7.5.7, §7.6.6, §7.7.8, §7.8.5, §7.10.2,
//! §9.10.3, §9.13.2), driven by the schema.
//!
//! An element's name is the node's identifier and its namespace is the XML
//! namespace of the node's module. A container holds its children as
//! subelements, a leaf its value as text, a leaf-list is one element per value,
//! a list one element per entry with the keys first, in `key` order. An
//! identityref is written as a qualified name, with a prefix declared on the
//! element when the identity is in another module.
//!
//! Not supported: attributes other than `xmlns` (NETCONF `operation`, the
//! `insert`/`key`/`value` attributes), `anyxml`, mixed content. An instance
//! identifier is written with the prefixes it has in ydb (module names, as in
//! RFC 7951 §6.11) and those prefixes are declared on its element.

use super::json::MountAt;
use super::types::Type;
use super::{data_child, data_names, leafref_names, Found, SKind, SNode, SchemaSet};
use crate::error::{Error, Result};
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::yang::LeafType;

// --- a small XML reader ------------------------------------------------------

/// An element with its namespace resolved.
#[derive(Debug)]
struct Elem {
    ns: String,
    local: String,
    /// Namespace declarations in scope: prefix (`""` is the default) → URI.
    scope: Vec<(String, String)>,
    children: Vec<Elem>,
    text: String,
}

fn xml_err<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Validation(format!("XML: {}", msg.into())))
}

fn unescape(s: &str) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let Some(j) = rest[i..].find(';') else {
            return xml_err("`&` without `;`");
        };
        let ent = &rest[i + 1..i + j];
        match ent {
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "amp" => out.push('&'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            e if e.starts_with("#x") => out.push(
                u32::from_str_radix(&e[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| {
                        Error::Validation(format!("XML: bad character reference `&{e};`"))
                    })?,
            ),
            e if e.starts_with('#') => out.push(
                e[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| {
                        Error::Validation(format!("XML: bad character reference `&{e};`"))
                    })?,
            ),
            e => return xml_err(format!("unknown entity `&{e};`")),
        }
        rest = &rest[i + j + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

struct Reader<'a> {
    s: &'a str,
    i: usize,
}

impl<'a> Reader<'a> {
    fn rest(&self) -> &'a str {
        &self.s[self.i..]
    }

    fn skip_misc(&mut self) -> Result<()> {
        loop {
            let t = self.rest().trim_start();
            self.i = self.s.len() - t.len();
            if t.starts_with("<?") {
                let Some(e) = t.find("?>") else {
                    return xml_err("unterminated `<?`");
                };
                self.i += e + 2;
            } else if t.starts_with("<!--") {
                let Some(e) = t.find("-->") else {
                    return xml_err("unterminated comment");
                };
                self.i += e + 3;
            } else {
                return Ok(());
            }
        }
    }

    /// Elements up to the end of input or a closing tag.
    fn elements(&mut self, scope: &[(String, String)]) -> Result<(Vec<Elem>, String)> {
        let mut out = Vec::new();
        let mut text = String::new();
        loop {
            let r = self.rest();
            if r.is_empty() || r.starts_with("</") {
                return Ok((out, text));
            }
            if r.starts_with("<?") || r.starts_with("<!--") {
                self.skip_misc()?;
            } else if let Some(c) = r.strip_prefix("<![CDATA[") {
                let Some(e) = c.find("]]>") else {
                    return xml_err("unterminated CDATA");
                };
                text.push_str(&c[..e]);
                self.i += 9 + e + 3;
            } else if r.starts_with('<') {
                out.push(self.element(scope)?);
            } else {
                let e = r.find('<').unwrap_or(r.len());
                text.push_str(&unescape(&r[..e])?);
                self.i += e;
            }
        }
    }

    fn name(&mut self) -> &'a str {
        let r = self.rest();
        let e = r
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '>' | '='))
            .unwrap_or(r.len());
        self.i += e;
        &r[..e]
    }

    fn element(&mut self, outer: &[(String, String)]) -> Result<Elem> {
        self.i += 1; // '<'
        let qname = self.name().to_owned();
        if qname.is_empty() {
            return xml_err("an element name is expected after `<`");
        }
        let mut scope = outer.to_vec();
        let mut decls: Vec<(String, String)> = Vec::new();
        loop {
            let t = self.rest().trim_start();
            self.i = self.s.len() - t.len();
            if t.starts_with("/>") || t.starts_with('>') {
                break;
            }
            let attr = self.name().to_owned();
            if attr.is_empty() {
                return xml_err(format!("bad attribute in `<{qname}`"));
            }
            let t = self.rest().trim_start();
            self.i = self.s.len() - t.len();
            let Some(t) = t.strip_prefix('=') else {
                return xml_err(format!("attribute `{attr}` has no value"));
            };
            let t = t.trim_start();
            let q = t.chars().next();
            if !matches!(q, Some('"' | '\'')) {
                return xml_err(format!("attribute `{attr}` value is not quoted"));
            }
            let q = q.unwrap();
            let Some(e) = t[1..].find(q) else {
                return xml_err(format!("attribute `{attr}` value is not closed"));
            };
            let val = unescape(&t[1..1 + e])?;
            self.i = self.s.len() - t.len() + 1 + e + 1;
            if attr == "xmlns" {
                decls.push((String::new(), val));
            } else if let Some(p) = attr.strip_prefix("xmlns:") {
                decls.push((p.to_owned(), val));
            } else {
                return xml_err(format!("attribute `{attr}` on `{qname}` is not supported"));
            }
        }
        for (p, u) in decls {
            scope.retain(|(q, _)| *q != p);
            scope.push((p, u));
        }
        let (pfx, local) = match qname.split_once(':') {
            Some((p, l)) => (p.to_owned(), l.to_owned()),
            None => (String::new(), qname.clone()),
        };
        let ns = scope
            .iter()
            .find(|(p, _)| *p == pfx)
            .map(|(_, u)| u.clone())
            .unwrap_or_default();
        if self.rest().starts_with("/>") {
            self.i += 2;
            return Ok(Elem {
                ns,
                local,
                scope,
                children: Vec::new(),
                text: String::new(),
            });
        }
        self.i += 1; // '>'
        let (children, text) = self.elements(&scope)?;
        let r = self.rest();
        let Some(r) = r.strip_prefix("</") else {
            return xml_err(format!("`<{qname}>` is not closed"));
        };
        let Some(e) = r.find('>') else {
            return xml_err("unterminated closing tag");
        };
        if r[..e].trim() != qname {
            return xml_err(format!("`</{}>` closes `<{qname}>`", r[..e].trim()));
        }
        self.i += 2 + e + 1;
        Ok(Elem {
            ns,
            local,
            scope,
            children,
            text,
        })
    }
}

fn parse_fragment(s: &str) -> Result<Vec<Elem>> {
    let mut r = Reader { s, i: 0 };
    r.skip_misc()?;
    let (els, text) = r.elements(&[])?;
    if !r.rest().is_empty() {
        return xml_err("unexpected closing tag");
    }
    if !text.trim().is_empty() {
        return xml_err("text outside any element");
    }
    Ok(els)
}

// --- encoding ----------------------------------------------------------------

impl SchemaSet {
    fn ns_of(&self, module: &str) -> &str {
        self.modules
            .iter()
            .find(|m| m.name == module)
            .map_or("", |m| m.namespace.as_str())
    }

    fn module_of_ns(&self, ns: &str) -> Option<&str> {
        self.modules
            .iter()
            .find(|m| m.namespace == ns)
            .map(|m| m.name.as_str())
    }

    fn prefix_of<'a>(&'a self, module: &'a str) -> &'a str {
        self.modules
            .iter()
            .find(|m| m.name == module)
            .map_or(module, |m| m.prefix.as_str())
    }

    /// XML of the data at `at` in `data`: at the root the top-level elements one
    /// after the other, at a node that node's element (a list entry: its element).
    pub fn to_xml(&self, data: &Node, at: &Path) -> Result<String> {
        self.encode_xml_with(data, at, &|_| None)
    }

    pub(crate) fn encode_xml_with(
        &self,
        data: &Node,
        at: &Path,
        mounts: MountAt<'_>,
    ) -> Result<String> {
        let Some(node) = data.at_path(at) else {
            return Err(Error::NotFound(format!("{at}")));
        };
        let mut out = String::new();
        match self.find(at) {
            Some(Found::Root) => self.x_level(node, &self.roots, None, at, mounts, &mut out)?,
            Some(Found::Node(s)) => self.x_node(node, s, at, None, mounts, &mut out)?,
            Some(Found::Entry(l)) => self.x_entry(node, l, at, None, mounts, &mut out)?,
            _ => return xml_err(format!("{at}: not a container, list, list entry or leaf")),
        }
        Ok(out)
    }

    fn x_level(
        &self,
        node: &Node,
        schema: &[SNode],
        parent_ns: Option<&str>,
        at: &Path,
        mounts: MountAt<'_>,
        out: &mut String,
    ) -> Result<()> {
        self.x_level_in(node, schema, parent_ns, at, mounts, out)?;
        // A mount point the schema does not define.
        for (k, child) in node.children() {
            let name = k.to_string();
            if data_child(schema, &name).is_some() {
                continue;
            }
            let p = at.join(Seg::Key(name.clone()));
            if let Some(m) = mounts(&p) {
                open(out, &name, parent_ns, parent_ns.unwrap_or(""), &[]);
                m.x_level(child, &m.roots, None, &p, mounts, out)?;
                close(out, &name);
            }
        }
        Ok(())
    }

    fn x_level_in(
        &self,
        node: &Node,
        schema: &[SNode],
        parent_ns: Option<&str>,
        at: &Path,
        mounts: MountAt<'_>,
        out: &mut String,
    ) -> Result<()> {
        for s in schema {
            match s.kind {
                SKind::Choice { .. } | SKind::Case => {
                    self.x_level_in(node, &s.children, parent_ns, at, mounts, out)?
                }
                _ if !s.is_data() => {}
                _ => {
                    let Some(child) = node
                        .get(&s.name)
                        .or_else(|| node.get(&format!("{}:{}", s.module, s.name)))
                    else {
                        continue;
                    };
                    let p = at.join(Seg::Key(s.name.clone()));
                    self.x_node(child, s, &p, parent_ns, mounts, out)?;
                }
            }
        }
        Ok(())
    }

    fn x_node(
        &self,
        n: &Node,
        s: &SNode,
        at: &Path,
        parent_ns: Option<&str>,
        mounts: MountAt<'_>,
        out: &mut String,
    ) -> Result<()> {
        let ns = self.ns_of(&s.module);
        match &s.kind {
            SKind::Container { .. } => {
                open(out, &s.name, parent_ns, ns, &[]);
                match mounts(at) {
                    Some(m) => m.x_level(n, &m.roots, None, at, mounts, out)?,
                    None => self.x_level(n, &s.children, Some(ns), at, mounts, out)?,
                }
                close(out, &s.name);
            }
            SKind::List { .. } => {
                for (seg, e) in n.entries() {
                    self.x_entry(e, s, &at.join(seg), parent_ns, mounts, out)?;
                }
            }
            SKind::LeafList { ty, .. } => {
                for (seg, v) in n.entries() {
                    self.x_leaf(ty, v, s, &at.join(seg), parent_ns, out)?;
                }
            }
            SKind::Leaf { ty, .. } => self.x_leaf(ty, n, s, at, parent_ns, out)?,
            _ => {
                open(out, &s.name, parent_ns, ns, &[]);
                out.push_str(&escape(n.as_str().unwrap_or("")));
                close(out, &s.name);
            }
        }
        Ok(())
    }

    /// A list entry: the keys first, in `key` order (§7.8.5), then the rest.
    fn x_entry(
        &self,
        e: &Node,
        l: &SNode,
        at: &Path,
        parent_ns: Option<&str>,
        mounts: MountAt<'_>,
        out: &mut String,
    ) -> Result<()> {
        let ns = self.ns_of(&l.module);
        open(out, &l.name, parent_ns, ns, &[]);
        if let SKind::List { keys, .. } = &l.kind {
            for k in keys {
                if let (Some(child), Some(ks)) = (e.get(k), data_child(&l.children, k)) {
                    self.x_node(
                        child,
                        ks,
                        &at.join(Seg::Key(k.clone())),
                        Some(ns),
                        mounts,
                        out,
                    )?;
                }
            }
            let rest: Vec<SNode> = l
                .children
                .iter()
                .filter(|c| !keys.contains(&c.name))
                .cloned()
                .collect();
            self.x_level(e, &rest, Some(ns), at, mounts, out)?;
        } else {
            self.x_level(e, &l.children, Some(ns), at, mounts, out)?;
        }
        close(out, &l.name);
        Ok(())
    }

    fn x_leaf(
        &self,
        ty: &Type,
        v: &Node,
        s: &SNode,
        at: &Path,
        parent_ns: Option<&str>,
        out: &mut String,
    ) -> Result<()> {
        let Some(text) = v.as_str() else {
            return xml_err(format!("{at}: a scalar value is expected"));
        };
        let leaf = data_names(at);
        let mut decls: Vec<(String, String)> = Vec::new();
        let value = self.x_text(ty, text, &s.module, &leaf, &mut decls, 0);
        open(out, &s.name, parent_ns, self.ns_of(&s.module), &decls);
        out.push_str(&escape(&value));
        close(out, &s.name);
        Ok(())
    }

    /// The text of a value (§9.10.3 for identityref, §9.13.2 for instance-identifier);
    /// namespace declarations the text needs are added to `decls`.
    fn x_text(
        &self,
        ty: &Type,
        text: &str,
        module: &str,
        leaf: &[String],
        decls: &mut Vec<(String, String)>,
        depth: usize,
    ) -> String {
        if depth > 16 {
            return text.to_owned();
        }
        match ty.base {
            LeafType::Identityref => match self.identity(text, &ty.module) {
                Some((m, n)) if m == module => n,
                Some((m, n)) => {
                    let p = self.prefix_of(&m).to_owned();
                    let ns = self.ns_of(&m).to_owned();
                    if !decls.iter().any(|(q, _)| *q == p) {
                        decls.push((p.clone(), ns));
                    }
                    format!("{p}:{n}")
                }
                None => text.to_owned(),
            },
            LeafType::InstanceIdentifier => {
                // Prefixes in ydb are module names; declare each one used.
                for m in &self.modules {
                    if text.contains(&format!("{}:", m.name))
                        && !decls.iter().any(|(q, _)| *q == m.name)
                    {
                        decls.push((m.name.clone(), m.namespace.clone()));
                    }
                }
                text.to_owned()
            }
            LeafType::Leafref => {
                let Some(path) = ty.path.as_deref() else {
                    return text.to_owned();
                };
                let names = leafref_names(path, leaf);
                match self.find_names(&names).map(|n| &n.kind) {
                    Some(SKind::Leaf { ty: t, .. } | SKind::LeafList { ty: t, .. }) => {
                        self.x_text(t, text, module, &names, decls, depth + 1)
                    }
                    _ => text.to_owned(),
                }
            }
            LeafType::Union => {
                let env = super::data::Env {
                    set: self,
                    leaf: leaf.to_vec(),
                    data: None,
                };
                match ty.union.iter().find(|m| m.check(text, &env).is_ok()) {
                    Some(m) => self.x_text(m, text, module, leaf, decls, depth + 1),
                    None => text.to_owned(),
                }
            }
            _ => text.to_owned(),
        }
    }

    // -- decoding -------------------------------------------------------------

    /// Read XML for the node at `at` (the root: top-level elements, one after
    /// the other; a node: its element) and return the node to write at `at`.
    pub fn from_xml(&self, xml: &str, at: &Path) -> Result<Node> {
        self.decode_xml_with(xml, at, &|_| None)
    }

    pub(crate) fn decode_xml_with(
        &self,
        xml: &str,
        at: &Path,
        mounts: MountAt<'_>,
    ) -> Result<Node> {
        let els = parse_fragment(xml)?;
        match self.find(at) {
            Some(Found::Root) => self.xd_children(&els, &self.roots, at, mounts),
            Some(Found::Node(s)) | Some(Found::Entry(s)) => {
                let [e] = els.as_slice() else {
                    return xml_err(format!("{at}: exactly one element is expected"));
                };
                self.xd_check_name(e, s, at)?;
                match &s.kind {
                    SKind::List { .. } => self.xd_entry(e, s, at, mounts),
                    _ => self.xd_node(&[e], s, at, mounts),
                }
            }
            _ => xml_err(format!("{at}: not a container, list, list entry or leaf")),
        }
    }

    fn xd_check_name(&self, e: &Elem, s: &SNode, at: &Path) -> Result<()> {
        if e.local != s.name || self.module_of_ns(&e.ns) != Some(s.module.as_str()) {
            return xml_err(format!(
                "{at}: element `{}` (namespace `{}`) is not `{}` of module `{}`",
                e.local, e.ns, s.name, s.module
            ));
        }
        Ok(())
    }

    /// Group `els` by schema node, in the order of first appearance.
    fn xd_children(
        &self,
        els: &[Elem],
        schema: &[SNode],
        at: &Path,
        mounts: MountAt<'_>,
    ) -> Result<Node> {
        let mut out = Node::map();
        let mut groups: Vec<(String, &SNode, Vec<&Elem>)> = Vec::new();
        for e in els {
            // A mount point the schema does not define.
            let p = at.join(Seg::Key(e.local.clone()));
            let module = self.module_of_ns(&e.ns).unwrap_or_default();
            let found = data_child(schema, &format!("{module}:{}", e.local))
                .or_else(|| data_child(schema, &e.local).filter(|s| s.module == module));
            let Some(s) = found else {
                if let Some(m) = mounts(&p) {
                    out.insert(
                        e.local.clone(),
                        m.xd_children(&e.children, &m.roots, &p, mounts)?,
                    );
                    continue;
                }
                return xml_err(format!(
                    "{at}: element `{}` (namespace `{}`) is not defined in the schema",
                    e.local, e.ns
                ));
            };
            match groups.iter_mut().find(|(n, _, _)| *n == s.name) {
                Some((_, _, v)) => v.push(e),
                None => groups.push((s.name.clone(), s, vec![e])),
            }
        }
        for (name, s, group) in groups {
            let p = at.join(Seg::Key(name.clone()));
            let n = self.xd_node(&group, s, &p, mounts)?;
            out.insert(name, n);
        }
        Ok(out)
    }

    fn xd_node(&self, group: &[&Elem], s: &SNode, at: &Path, mounts: MountAt<'_>) -> Result<Node> {
        match &s.kind {
            SKind::Container { .. } => {
                let [e] = group else {
                    return xml_err(format!("{at}: a container occurs once"));
                };
                match mounts(at) {
                    Some(m) => m.xd_children(&e.children, &m.roots, at, mounts),
                    None => {
                        self.xd_text_free(e, at)?;
                        self.xd_children(&e.children, &s.children, at, mounts)
                    }
                }
            }
            SKind::List { .. } => {
                let mut seq = Node::seq();
                for e in group {
                    seq.push(self.xd_entry(e, s, at, mounts)?);
                }
                Ok(seq)
            }
            SKind::LeafList { ty, .. } => {
                let mut seq = Node::seq();
                for e in group {
                    seq.push(Node::scalar(self.xd_value(ty, e, at)?));
                }
                Ok(seq)
            }
            SKind::Leaf { ty, .. } => {
                let [e] = group else {
                    return xml_err(format!("{at}: a leaf occurs once"));
                };
                if mounts(at).is_some() {
                    let m = mounts(at).unwrap();
                    return m.xd_children(&e.children, &m.roots, at, mounts);
                }
                Ok(Node::scalar(self.xd_value(ty, e, at)?))
            }
            _ => Ok(Node::scalar(group[0].text.clone())),
        }
    }

    fn xd_text_free(&self, e: &Elem, at: &Path) -> Result<()> {
        if !e.text.trim().is_empty() {
            return xml_err(format!(
                "{at}: text in `{}`, which has subelements",
                e.local
            ));
        }
        Ok(())
    }

    fn xd_entry(&self, e: &Elem, l: &SNode, at: &Path, mounts: MountAt<'_>) -> Result<Node> {
        self.xd_text_free(e, at)?;
        // Mount points below an entry are found by the entry's concrete path,
        // which its key elements give.
        let mut entry_at = at.clone();
        if let SKind::List { keys, .. } = &l.kind {
            let kv: Option<Vec<(String, String)>> = keys
                .iter()
                .map(|k| {
                    e.children
                        .iter()
                        .find(|c| c.local == *k)
                        .map(|c| (k.clone(), c.text.clone()))
                })
                .collect();
            if let Some(kv) = kv {
                entry_at = at.join(Seg::Keys(kv));
            }
        }
        self.xd_children(&e.children, &l.children, &entry_at, mounts)
    }

    /// The stored text of a value: identityref and instance-identifier prefixes
    /// are replaced by module names, using the namespaces in scope.
    fn xd_value(&self, ty: &Type, e: &Elem, at: &Path) -> Result<String> {
        if !e.children.is_empty() {
            return xml_err(format!("{at}: `{}` has subelements but is a leaf", e.local));
        }
        let (idref, instid) = prefix_kinds(ty, 0);
        let text = e.text.as_str();
        if idref {
            let t = text.trim();
            let (p, name) = t.split_once(':').unwrap_or(("", t));
            let ns = e
                .scope
                .iter()
                .find(|(q, _)| q == p)
                .map(|(_, u)| u.as_str())
                .unwrap_or("");
            return match self.module_of_ns(ns) {
                Some(m) if p.is_empty() && self.module_of_ns(&e.ns) == Some(m) => {
                    Ok(name.to_owned())
                }
                Some(m) => Ok(format!("{m}:{name}")),
                None => Ok(t.to_owned()),
            };
        }
        if instid {
            let mut t = text.trim().to_owned();
            for (p, u) in &e.scope {
                if let (false, Some(m)) = (p.is_empty(), self.module_of_ns(u)) {
                    t = t.replace(&format!("{p}:"), &format!("{m}:"));
                }
            }
            return Ok(t);
        }
        Ok(text.to_owned())
    }
}

/// Does a value of `ty` carry namespace prefixes: (identityref, instance-identifier)?
fn prefix_kinds(ty: &Type, depth: usize) -> (bool, bool) {
    if depth > 16 {
        return (false, false);
    }
    match ty.base {
        LeafType::Identityref => (true, false),
        LeafType::InstanceIdentifier => (false, true),
        LeafType::Union => ty.union.iter().fold((false, false), |a, m| {
            let b = prefix_kinds(m, depth + 1);
            (a.0 || b.0, a.1 || b.1)
        }),
        _ => (false, false),
    }
}

fn open(
    out: &mut String,
    name: &str,
    parent_ns: Option<&str>,
    ns: &str,
    decls: &[(String, String)],
) {
    out.push('<');
    out.push_str(name);
    if parent_ns != Some(ns) && !ns.is_empty() {
        out.push_str(&format!(" xmlns=\"{}\"", escape_attr(ns)));
    }
    for (p, u) in decls {
        out.push_str(&format!(" xmlns:{p}=\"{}\"", escape_attr(u)));
    }
    out.push('>');
}

fn close(out: &mut String, name: &str) {
    out.push_str("</");
    out.push_str(name);
    out.push('>');
}

fn escape_attr(s: &str) -> String {
    escape(s).replace('"', "&quot;")
}
