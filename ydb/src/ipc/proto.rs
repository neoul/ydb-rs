//! Wire protocol: length-prefixed (u32 big-endian) JSON messages.

use serde::{Deserialize, Serialize};

use crate::change::{Change, Op};
use crate::error::{Error, Result};
use crate::node::{Kind, Node};
use crate::path::Path;

/// Largest accepted frame.
pub(crate) const MAX_FRAME: usize = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Msg {
    /// First message on every connection, in both directions.
    Hello {
        name: String,
        publisher: bool,
        writable: bool,
        subscribe: bool,
    },
    /// Node-level changes made by `origin`.
    Patch {
        origin: String,
        changes: Vec<WireChange>,
    },
    /// Ask the peer to refresh `paths` (run its read hooks) and send them.
    SyncRequest { id: u64, paths: Vec<Path> },
    /// Answer to `SyncRequest`: the current content of the requested paths.
    SyncResponse { id: u64, changes: Vec<WireChange> },
    /// Ask the instance `target` (the origin of some data) to write or delete.
    Whisper {
        target: String,
        from: String,
        op: WhisperOp,
        path: Path,
        yaml: Option<String>,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WhisperOp {
    Write,
    Delete,
}

/// A change without subtree content (containers travel as empty shells).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub(crate) struct WireChange {
    pub op: char,
    pub path: Path,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<char>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
}

fn kind_char(k: Kind) -> char {
    match k {
        Kind::Scalar => 's',
        Kind::Map => 'm',
        Kind::OMap => 'o',
        Kind::Seq => 'q',
    }
}

impl WireChange {
    pub fn create(path: Path, node: &Node, with_origin: bool) -> Self {
        WireChange {
            op: 'c',
            path,
            kind: Some(kind_char(node.kind())),
            value: node.as_str().filter(|s| !s.is_empty()).map(str::to_owned),
            tag: node.tag.clone(),
            origin: if with_origin {
                node.origin.as_deref().map(str::to_owned)
            } else {
                None
            },
        }
    }

    pub fn from_change(c: &Change) -> Self {
        match (&c.op, &c.new) {
            (Op::Delete, _) | (_, None) => WireChange {
                op: 'd',
                path: c.path.clone(),
                kind: None,
                value: None,
                tag: None,
                origin: None,
            },
            (op, Some(n)) => {
                let mut w = WireChange::create(c.path.clone(), n, false);
                w.op = op.as_char();
                w
            }
        }
    }

    pub fn op(&self) -> Result<Op> {
        Op::from_char(self.op).ok_or_else(|| Error::Protocol(format!("unknown op `{}`", self.op)))
    }

    pub fn node(&self) -> Result<Node> {
        let mut n = match self.kind.unwrap_or('s') {
            's' => Node::scalar(self.value.clone().unwrap_or_default()),
            'm' => Node::map(),
            'o' => Node::omap(),
            'q' => Node::seq(),
            k => return Err(Error::Protocol(format!("unknown node kind `{k}`"))),
        };
        n.tag.clone_from(&self.tag);
        Ok(n)
    }
}

/// Snapshot of `node` (and its subtree) as creation records at `base`.
/// The node at `base` itself is included unless `base` is the root.
pub(crate) fn snapshot(base: &Path, node: &Node, filter: Option<&str>) -> Vec<WireChange> {
    fn rec(path: &mut Path, n: &Node, filter: Option<&str>, out: &mut Vec<WireChange>) {
        if filter.is_none_or(|f| n.origin() == Some(f)) {
            out.push(WireChange::create(path.clone(), n, true));
        }
        for (k, c) in n.children() {
            path.push(k.to_seg());
            rec(path, c, filter, out);
            path.pop();
        }
    }
    let mut out = Vec::new();
    let mut path = base.clone();
    if base.is_empty() {
        for (k, c) in node.children() {
            path.push(k.to_seg());
            rec(&mut path, c, filter, &mut out);
            path.pop();
        }
    } else {
        rec(&mut path, node, filter, &mut out);
    }
    out
}

pub(crate) fn encode(msg: &Msg) -> Vec<u8> {
    let body = serde_json::to_vec(msg).expect("messages always serialize");
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// Take one complete frame from the front of `buf`.
pub(crate) fn decode(buf: &mut Vec<u8>) -> Result<Option<Msg>> {
    if buf.len() < 4 {
        return Ok(None);
    }
    let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
    if len > MAX_FRAME {
        return Err(Error::Protocol(format!(
            "frame of {len} bytes is too large"
        )));
    }
    if buf.len() < 4 + len {
        return Ok(None);
    }
    let msg = serde_json::from_slice(&buf[4..4 + len]).map_err(|e| Error::Protocol(e.to_string()));
    buf.drain(..4 + len);
    msg.map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing() {
        let m = Msg::Patch {
            origin: "a.1".into(),
            changes: vec![WireChange::create(
                Path::parse(".x[0]").unwrap(),
                &Node::scalar("v"),
                false,
            )],
        };
        let mut buf = encode(&m);
        buf.extend(encode(&Msg::SyncRequest {
            id: 7,
            paths: vec![Path::root()],
        }));
        let tail = buf.split_off(buf.len() - 3);
        assert_eq!(decode(&mut buf).unwrap(), Some(m));
        assert_eq!(decode(&mut buf).unwrap(), None);
        buf.extend(tail);
        assert!(matches!(
            decode(&mut buf).unwrap(),
            Some(Msg::SyncRequest { id: 7, .. })
        ));
        assert!(buf.is_empty());
    }
}
