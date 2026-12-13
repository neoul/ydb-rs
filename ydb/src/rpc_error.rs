//! The `rpc-error` of RFC 6241 §4.3: how [`crate::Yangdb`], the application layer, shows an
//! error (docs/error-model-design.md).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use crate::error::{Error, Layer};
use crate::path::{Path, Seg};
use crate::schema::{Found, SchemaSet};

/// The elements of one `<rpc-error>`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RpcError {
    /// `transport`, `rpc`, `protocol` or `application`.
    pub error_type: &'static str,
    /// The `error-tag`.
    pub error_tag: String,
    /// The `error-app-tag`.
    pub error_app_tag: Option<String>,
    /// The XPath of the node, with module prefixes.
    pub error_path: Option<String>,
    /// The namespace of each prefix in `error_path`.
    pub namespaces: BTreeMap<String, String>,
    /// The reason for people.
    pub error_message: String,
    /// The `error-info` elements: name and value.
    pub error_info: Vec<(String, String)>,
}

impl RpcError {
    pub(crate) fn new(schema: Option<&SchemaSet>, e: &Error) -> RpcError {
        let tag = e.error_tag();
        // the types that RFC 6241 Appendix A permits for each tag
        let error_type = match (e.layer(), tag) {
            (_, "malformed-message") => "rpc",
            (Layer::Transport, "operation-not-supported") => "protocol",
            (Layer::Transport, _) => "transport",
            (Layer::Protocol, _) => "protocol",
            (Layer::Data | Layer::Schema, _) => "application",
        };
        let mut error_info = e.error_info().to_vec();
        if let Some(owner) = e.lock_owner() {
            error_info.push(("session-id".into(), owner.into()));
        }
        let mut namespaces = BTreeMap::new();
        let path = match e {
            Error::Constraint(i) => Some(i.path.clone()),
            _ => e.error_path().and_then(|p| Path::parse(&p).ok()),
        };
        RpcError {
            error_type,
            error_tag: tag.to_owned(),
            error_app_tag: e.error_app_tag().map(str::to_owned),
            error_path: path.map(|p| xpath(schema, &p, &mut namespaces)),
            namespaces,
            error_message: e.message(),
            error_info,
        }
    }

    /// The `<rpc-error>` element.
    pub fn to_xml(&self) -> String {
        let mut x = String::from("<rpc-error>\n");
        let mut element = |name: &str, attrs: &str, value: &str| {
            let _ = writeln!(x, "  <{name}{attrs}>{}</{name}>", escape(value));
        };
        element("error-type", "", self.error_type);
        element("error-tag", "", &self.error_tag);
        element("error-severity", "", "error");
        if let Some(t) = &self.error_app_tag {
            element("error-app-tag", "", t);
        }
        if let Some(p) = &self.error_path {
            let mut attrs = String::new();
            for (prefix, ns) in &self.namespaces {
                let _ = write!(attrs, " xmlns:{prefix}=\"{}\"", escape(ns));
            }
            element("error-path", &attrs, p);
        }
        element("error-message", "", &self.error_message);
        if !self.error_info.is_empty() {
            x.push_str("  <error-info>\n");
            for (name, value) in &self.error_info {
                let _ = writeln!(x, "    <{name}>{}</{name}>", escape(value));
            }
            x.push_str("  </error-info>\n");
        }
        x.push_str("</rpc-error>\n");
        x
    }
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// An XPath string literal.
fn literal(v: &str) -> String {
    if v.contains('\'') {
        format!("\"{v}\"")
    } else {
        format!("'{v}'")
    }
}

/// `path` as an absolute XPath. A node that the schema does not have gets the prefix of its
/// parent.
fn xpath(
    schema: Option<&SchemaSet>,
    path: &Path,
    namespaces: &mut BTreeMap<String, String>,
) -> String {
    let segs = path.segments();
    let mut out = String::new();
    let mut prefix = String::new();
    for (i, seg) in segs.iter().enumerate() {
        match seg {
            Seg::Key(name) => {
                let at = Path(segs[..=i].to_vec());
                let node = schema.and_then(|s| match s.find(&at) {
                    Some(Found::Node(n) | Found::Entry(n)) => Some((s, n)),
                    _ => None,
                });
                if let Some((s, n)) = node {
                    if let Some(m) = s.modules().iter().find(|m| m.name == n.module) {
                        prefix = format!("{}:", m.prefix);
                        namespaces.insert(m.prefix.clone(), m.namespace.clone());
                    }
                }
                let local = name.split_once(':').map_or(name.as_str(), |(_, l)| l);
                let _ = write!(out, "/{prefix}{local}");
            }
            Seg::Keys(keys) => {
                for (k, v) in keys {
                    let k = if k == "." {
                        ".".to_owned()
                    } else {
                        format!("{prefix}{k}")
                    };
                    let _ = write!(out, "[{k}={}]", literal(v));
                }
            }
            // XPath counts from 1
            Seg::Index(n) => {
                let _ = write!(out, "[{}]", n + 1);
            }
        }
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}
