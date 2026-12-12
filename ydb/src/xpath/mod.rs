//! An XPath 1.0 interpreter for YANG `when` and `must` (RFC 7950 §6.4).
//!
//! The interpreter does not know ydb's data model. It works on any tree that
//! implements [`XNode`], so it is tested on a toy tree and then bound to ydb
//! data. Implemented from the W3C Recommendation of 16 November 1999, sections
//! 2 (location paths), 3 (expressions) and 4 (core function library).
//!
//! * Axes: all except `attribute` and `namespace`, which select nothing (YANG
//!   data has no attributes and no namespace nodes).
//! * Variables are never bound; a reference is an error (RFC 7950 §6.4.1).
//! * `id()` selects nothing (no node has an ID); `lang()` is false (no
//!   `xml:lang`).
//! * Further functions, such as the YANG ones of RFC 7950 §10, are added with a
//!   [`Library`].
//!
//! ```
//! use ydb::xpath::Xpath;
//! let e = Xpath::parse("count(a/b) > 1 and not(c)").unwrap();
//! assert_eq!(e.source(), "count(a/b) > 1 and not(c)");
//! assert!(Xpath::parse("a[").is_err());
//! ```

mod eval;
mod func;
mod lex;
mod parse;
#[cfg(test)]
mod tests;

use std::fmt;

/// Why an expression could not be parsed or evaluated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XPathError(pub String);

impl fmt::Display for XPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "XPath: {}", self.0)
    }
}

impl std::error::Error for XPathError {}

pub(crate) fn err<T>(msg: impl Into<String>) -> Result<T, XPathError> {
    Err(XPathError(msg.into()))
}

/// A node of the tree an expression is evaluated on. A handle: cheap to clone,
/// equal when it names the same node.
pub trait XNode: Clone + PartialEq {
    /// The parent; `None` for the root node.
    fn parent(&self) -> Option<Self>;
    /// The children, in document order.
    fn children(&self) -> Vec<Self>;
    /// The children with the local name `local`, in document order, with their place in
    /// [`XNode::order`] as in [`XNode::children`]. A tree can override it to make only
    /// those.
    fn children_named(&self, local: &str) -> Vec<Self> {
        let mut all = self.children();
        all.retain(|c| c.name().is_some_and(|(_, l)| l == local));
        all
    }
    /// `(namespace, local name)`; `None` for the root node. The namespace is
    /// whatever the prefix resolver of the [`Context`] returns for a prefix.
    fn name(&self) -> Option<(String, String)>;
    /// The string-value of the node.
    fn string_value(&self) -> String;

    /// Whether the node exists for an expression. It is asked only for nodes that a
    /// node test selected, never for every child, so an implementation may evaluate
    /// something lazily. A node that is not visible is left out of the step's result.
    /// The default is `true`.
    fn visible(&self) -> bool {
        true
    }

    /// The child indices from the root to this node. Comparing them gives
    /// document order (an ancestor comes before its descendants).
    fn order(&self) -> Vec<usize> {
        let mut path = Vec::new();
        let mut cur = self.clone();
        while let Some(p) = cur.parent() {
            let i = p.children().iter().position(|c| *c == cur).unwrap_or(0);
            path.push(i);
            cur = p;
        }
        path.reverse();
        path
    }
}

/// The result of evaluating an expression.
#[derive(Clone, Debug, PartialEq)]
pub enum Value<N> {
    /// Nodes in document order, without duplicates.
    NodeSet(Vec<N>),
    /// A boolean.
    Bool(bool),
    /// A number (IEEE 754 double).
    Num(f64),
    /// A string.
    Str(String),
}

/// Functions beyond the core library.
pub trait Library<N: XNode> {
    /// Call function `name` (as written in the expression) with `args`.
    /// `None` if this library has no such function.
    fn call(
        &self,
        name: &str,
        args: &[Value<N>],
        ctx: &Context<'_, N>,
    ) -> Option<Result<Value<N>, XPathError>>;
}

/// What an expression is evaluated against.
#[derive(Clone)]
pub struct Context<'a, N> {
    /// The context node.
    pub node: N,
    /// The context position (1-based).
    pub position: usize,
    /// The context size.
    pub size: usize,
    /// The node `current()` returns: the initial context node.
    pub current: N,
    /// The namespace of an unprefixed name (RFC 7950 §6.4.1: the namespace of
    /// the initial context node). `None` means the empty namespace.
    pub default_ns: Option<String>,
    /// Namespace of a prefix; `None` if the prefix is not declared.
    pub prefixes: &'a dyn Fn(&str) -> Option<String>,
    /// Extra functions.
    pub library: Option<&'a dyn Library<N>>,
}

impl<'a, N: XNode> Context<'a, N> {
    /// A context with `node` as context node, position and size 1, and no
    /// extra functions.
    pub fn new(node: N, prefixes: &'a dyn Fn(&str) -> Option<String>) -> Self {
        Context {
            current: node.clone(),
            node,
            position: 1,
            size: 1,
            default_ns: None,
            prefixes,
            library: None,
        }
    }

    pub(crate) fn at(&self, node: N, position: usize, size: usize) -> Self {
        Context {
            node,
            position,
            size,
            ..self.clone()
        }
    }
}

/// A parsed expression.
#[derive(Clone, Debug)]
pub struct Xpath {
    source: String,
    expr: parse::Expr,
}

impl Xpath {
    /// Parse `src`.
    pub fn parse(src: &str) -> Result<Xpath, XPathError> {
        let toks = lex::lex(src)?;
        let expr = parse::parse(toks)?;
        Ok(Xpath {
            source: src.to_owned(),
            expr,
        })
    }

    /// The expression as it was written.
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Evaluate against `ctx`.
    pub fn evaluate<N: XNode>(&self, ctx: &Context<'_, N>) -> Result<Value<N>, XPathError> {
        eval::eval(&self.expr, ctx)
    }

    /// Evaluate and convert the result as the `boolean()` function does.
    pub fn evaluate_bool<N: XNode>(&self, ctx: &Context<'_, N>) -> Result<bool, XPathError> {
        Ok(self.evaluate(ctx)?.to_bool())
    }
}

impl<N: XNode> Value<N> {
    /// As the XPath `boolean()` function converts.
    pub fn to_bool(&self) -> bool {
        match self {
            Value::NodeSet(n) => !n.is_empty(),
            Value::Bool(b) => *b,
            Value::Num(n) => *n != 0.0 && !n.is_nan(),
            Value::Str(s) => !s.is_empty(),
        }
    }

    /// As the XPath `string()` function converts.
    pub fn to_str(&self) -> String {
        match self {
            Value::NodeSet(n) => n.first().map(XNode::string_value).unwrap_or_default(),
            Value::Bool(b) => b.to_string(),
            Value::Num(n) => func::number_to_string(*n),
            Value::Str(s) => s.clone(),
        }
    }

    /// As the XPath `number()` function converts.
    pub fn to_num(&self) -> f64 {
        match self {
            Value::Num(n) => *n,
            Value::Bool(b) => f64::from(u8::from(*b)),
            other => func::string_to_number(&other.to_str()),
        }
    }
}
