//! Change records produced by every data operation.

use std::fmt;

use crate::node::Node;
use crate::path::Path;

/// What happened to a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Op {
    /// The node was created.
    Create,
    /// A scalar value (or its tag) was replaced.
    Replace,
    /// The node was deleted.
    Delete,
}

impl Op {
    /// libydb's one-letter code: `c`, `r` or `d`.
    pub fn as_char(self) -> char {
        match self {
            Op::Create => 'c',
            Op::Replace => 'r',
            Op::Delete => 'd',
        }
    }
    /// Inverse of [`Op::as_char`].
    pub fn from_char(c: char) -> Option<Op> {
        match c {
            'c' => Some(Op::Create),
            'r' => Some(Op::Replace),
            'd' => Some(Op::Delete),
            _ => None,
        }
    }
}

/// One node-level change.
///
/// Every node touched by an operation is reported, containers included.
/// Creations are listed parent first; deletions are listed children first
/// (sequences from the last entry), so replaying the list in order always
/// works. For containers, `old`/`new` hold an empty node of the same kind and
/// tag; for scalars they hold the value.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    /// What happened.
    pub op: Op,
    /// Where it happened.
    pub path: Path,
    /// The node before the change (`Replace`, `Delete`).
    pub old: Option<Node>,
    /// The node after the change (`Create`, `Replace`).
    pub new: Option<Node>,
}

impl Change {
    /// The new scalar value, if any.
    pub fn value(&self) -> Option<&str> {
        self.new.as_ref().and_then(Node::as_str)
    }
    /// The previous scalar value, if any.
    pub fn old_value(&self) -> Option<&str> {
        self.old.as_ref().and_then(Node::as_str)
    }
    /// True if the changed node is a scalar.
    pub fn is_value(&self) -> bool {
        self.new
            .as_ref()
            .or(self.old.as_ref())
            .is_some_and(Node::is_scalar)
    }
}

impl fmt::Display for Change {
    /// `c .a.b = 1`, `r .a.b = 2 (was 1)`, `d .a.b`
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.op.as_char(), self.path)?;
        match self.op {
            Op::Create if self.is_value() => {
                write!(f, " = {}", crate::emit::scalar(self.value().unwrap_or("")))
            }
            Op::Replace => write!(
                f,
                " = {} (was {})",
                crate::emit::scalar(self.value().unwrap_or("")),
                crate::emit::scalar(self.old_value().unwrap_or(""))
            ),
            _ => Ok(()),
        }
    }
}
