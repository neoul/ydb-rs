//! The messages after the handshake (docs/ipc-design.md, "Message types",
//! "Ownership", "Subscriptions", "Requests, answers and acknowledgements"),
//! as structs, written and read as wire YAML.
//!
//! The session messages (`hello`, `welcome`, `error`, `ping`) are in
//! [`super::session`]; [`Message::from_text`] reads those too.

use super::session::{Invalid, Session};
use super::wire::{self, Limits, Value};

/// Error codes of `status: error` replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Code {
    BadRequest,
    NoOwner,
    OwnerLost,
    Timeout,
    ConnectionLost,
    NotOwner,
    Denied,
    Invalid,
    Busy,
    UnknownType,
}

impl Code {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Code::BadRequest => "bad_request",
            Code::NoOwner => "no_owner",
            Code::OwnerLost => "owner_lost",
            Code::Timeout => "timeout",
            Code::ConnectionLost => "connection_lost",
            Code::NotOwner => "not_owner",
            Code::Denied => "denied",
            Code::Invalid => "invalid",
            Code::Busy => "busy",
            Code::UnknownType => "unknown_type",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Code> {
        [
            Code::BadRequest,
            Code::NoOwner,
            Code::OwnerLost,
            Code::Timeout,
            Code::ConnectionLost,
            Code::NotOwner,
            Code::Denied,
            Code::Invalid,
            Code::Busy,
            Code::UnknownType,
        ]
        .into_iter()
        .find(|c| c.as_str() == s)
    }
}

/// What the hub does with the data of a lost provider (docs/ipc-design.md,
/// "Liveliness").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum OnLost {
    Remove,
    #[default]
    Stale,
    Keep,
}

impl OnLost {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            OnLost::Remove => "remove",
            OnLost::Stale => "stale",
            OnLost::Keep => "keep",
        }
    }
}

/// What a write does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Op {
    /// Merge the payload at the path.
    #[default]
    Merge,
    /// Delete the node at the path.
    Delete,
}

/// The scope of an acknowledgement (docs/ipc-design.md, "Acknowledgement scope").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Ack {
    /// The hub applied the write.
    #[default]
    Back2Back,
    /// The hub applied it and queued it to every matching subscriber.
    End2End,
}

/// The reply to a message with an `id`: `ack` for everything but a request,
/// `response` for a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    pub id: u64,
    /// True for the reply to a request.
    pub response: bool,
    pub result: Result<Option<Value>, (Code, String)>,
}

/// A message after the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    Session(Session),
    /// A provider claims a path (and everything below it).
    Claim {
        id: Option<u64>,
        datastore: String,
        path: String,
        priority: i64,
        on_lost: OnLost,
    },
    Unclaim {
        id: Option<u64>,
        datastore: String,
        path: String,
    },
    /// Peer to hub: a write. Hub to peer: a change, with `sub`.
    State {
        id: Option<u64>,
        ack: Ack,
        datastore: String,
        path: String,
        op: Op,
        payload: Option<Value>,
        /// Hub to peer: the subscription this belongs to.
        sub: Option<u64>,
        /// A write by a non-owner is dropped (`ignore`) instead of refused.
        ignore: bool,
    },
    /// Hub to peer: the node and what is below it is marked stale.
    Stale {
        datastore: String,
        path: String,
        sub: u64,
    },
    Event {
        id: Option<u64>,
        datastore: String,
        path: String,
        payload: Option<Value>,
        sub: Option<u64>,
    },
    Subscribe {
        id: u64,
        datastore: String,
        path: String,
        /// Send the current content first.
        initial: bool,
    },
    Unsubscribe {
        id: Option<u64>,
        sub: u64,
    },
    /// Hub to peer: the initial content of a subscription is complete.
    Synced {
        sub: u64,
    },
    Request {
        id: u64,
        /// Hub to owner: the requester's peer id.
        from: Option<String>,
        datastore: String,
        path: String,
        timeout_ms: Option<u64>,
        payload: Option<Value>,
    },
    /// Owner to hub: `to` is the requester; hub to requester: no `to`.
    Response {
        to: Option<String>,
        reply: Reply,
        /// Hub to peer, in the reply to `get`: the stale paths that touch the answer.
        stale: Vec<String>,
    },
    Ack(Reply),
    /// Requester to hub, hub to owner.
    Cancel {
        id: u64,
        from: Option<String>,
    },
    /// Read the content at a path once. The hub answers with a `response`.
    Get {
        id: u64,
        datastore: String,
        path: String,
    },
    /// Ask the hub for the peers (all, or those called `name`).
    Peers {
        id: u64,
        name: Option<String>,
    },
}

fn text<'a>(v: &'a Value, k: &str) -> Result<&'a str, String> {
    v.get(k)
        .ok_or_else(|| format!("`{k}` is missing"))?
        .as_str()
        .ok_or_else(|| format!("`{k}` must be a string"))
}

fn opt_text(v: &Value, k: &str) -> Result<Option<String>, String> {
    match v.get(k) {
        None => Ok(None),
        Some(x) => x
            .as_str()
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| format!("`{k}` must be a string")),
    }
}

fn num(v: &Value, k: &str) -> Result<u64, String> {
    let t = text(v, k)?;
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("`{k}` must be a number"));
    }
    t.parse().map_err(|_| format!("`{k}` is too large"))
}

fn opt_num(v: &Value, k: &str) -> Result<Option<u64>, String> {
    if v.get(k).is_none() {
        Ok(None)
    } else {
        num(v, k).map(Some)
    }
}

fn signed(v: &Value, k: &str) -> Result<Option<i64>, String> {
    let Some(x) = v.get(k) else { return Ok(None) };
    let t = x
        .as_str()
        .ok_or_else(|| format!("`{k}` must be a number"))?;
    t.parse::<i64>()
        .map(Some)
        .map_err(|_| format!("`{k}` must be a number"))
}

fn flag(v: &Value, k: &str) -> Result<Option<bool>, String> {
    match v.get(k).map(|x| x.as_str()) {
        None => Ok(None),
        Some(Some("true")) => Ok(Some(true)),
        Some(Some("false")) => Ok(Some(false)),
        _ => Err(format!("`{k}` must be true or false")),
    }
}

fn reply_from(v: &Value, response: bool) -> Result<Reply, String> {
    let id = num(v, "id")?;
    let result = match text(v, "status")? {
        "ok" => Ok(v.get("payload").cloned()),
        "error" => {
            let c = text(v, "code")?;
            Err((
                Code::parse(c).ok_or_else(|| format!("unknown error code `{c}`"))?,
                opt_text(v, "message")?.unwrap_or_default(),
            ))
        }
        other => return Err(format!("`status` must be ok or error, not `{other}`")),
    };
    Ok(Reply {
        id,
        response,
        result,
    })
}

fn message_from(ty: &str, v: &Value) -> Result<Message, String> {
    Ok(match ty {
        "claim" => Message::Claim {
            id: opt_num(v, "id")?,
            datastore: text(v, "datastore")?.to_owned(),
            path: text(v, "path")?.to_owned(),
            priority: signed(v, "priority")?.unwrap_or(0),
            on_lost: match opt_text(v, "on_lost")?.as_deref() {
                None | Some("stale") => OnLost::Stale,
                Some("remove") => OnLost::Remove,
                Some("keep") => OnLost::Keep,
                Some(o) => return Err(format!("`on_lost` is remove, stale or keep, not `{o}`")),
            },
        },
        "unclaim" => Message::Unclaim {
            id: opt_num(v, "id")?,
            datastore: text(v, "datastore")?.to_owned(),
            path: text(v, "path")?.to_owned(),
        },
        "state" => Message::State {
            id: opt_num(v, "id")?,
            ack: match opt_text(v, "ack")?.as_deref() {
                None | Some("back2back") => Ack::Back2Back,
                Some("end2end") => Ack::End2End,
                Some(o) => return Err(format!("`ack` is back2back or end2end, not `{o}`")),
            },
            datastore: text(v, "datastore")?.to_owned(),
            path: text(v, "path")?.to_owned(),
            op: match opt_text(v, "op")?.as_deref() {
                None | Some("merge") => Op::Merge,
                Some("delete") => Op::Delete,
                Some(o) => return Err(format!("`op` is merge or delete, not `{o}`")),
            },
            payload: v.get("payload").cloned(),
            sub: opt_num(v, "sub")?,
            ignore: match opt_text(v, "on_not_owner")?.as_deref() {
                None | Some("reject") => false,
                Some("ignore") => true,
                Some(o) => return Err(format!("`on_not_owner` is reject or ignore, not `{o}`")),
            },
        },
        "stale" => Message::Stale {
            datastore: text(v, "datastore")?.to_owned(),
            path: text(v, "path")?.to_owned(),
            sub: num(v, "sub")?,
        },
        "event" => Message::Event {
            id: opt_num(v, "id")?,
            datastore: text(v, "datastore")?.to_owned(),
            path: text(v, "path")?.to_owned(),
            payload: v.get("payload").cloned(),
            sub: opt_num(v, "sub")?,
        },
        "subscribe" => Message::Subscribe {
            id: num(v, "id")?,
            datastore: text(v, "datastore")?.to_owned(),
            path: text(v, "path")?.to_owned(),
            initial: flag(v, "initial")?.unwrap_or(true),
        },
        "unsubscribe" => Message::Unsubscribe {
            id: opt_num(v, "id")?,
            sub: num(v, "sub")?,
        },
        "synced" => Message::Synced {
            sub: num(v, "sub")?,
        },
        "request" => Message::Request {
            id: num(v, "id")?,
            from: opt_text(v, "from")?,
            datastore: text(v, "datastore")?.to_owned(),
            path: text(v, "path")?.to_owned(),
            timeout_ms: match v.get("timeout_ms") {
                None => None,
                Some(_) => Some(num(v, "timeout_ms")?),
            },
            payload: v.get("payload").cloned(),
        },
        "response" => Message::Response {
            to: opt_text(v, "to")?,
            reply: reply_from(v, true)?,
            stale: match v.get("stale") {
                None => Vec::new(),
                Some(l) => l
                    .as_list()
                    .ok_or("`stale` must be a list of paths")?
                    .iter()
                    .map(|p| {
                        p.as_str()
                            .map(str::to_owned)
                            .ok_or("`stale` must be a list of paths")
                    })
                    .collect::<Result<_, _>>()?,
            },
        },
        "get" => Message::Get {
            id: num(v, "id")?,
            datastore: text(v, "datastore")?.to_owned(),
            path: text(v, "path")?.to_owned(),
        },
        "ack" => Message::Ack(reply_from(v, false)?),
        "cancel" => Message::Cancel {
            id: num(v, "id")?,
            from: opt_text(v, "from")?,
        },
        "peers" => Message::Peers {
            id: num(v, "id")?,
            name: opt_text(v, "name")?,
        },
        _ => unreachable!(),
    })
}

fn s(k: &str, v: impl ToString) -> (String, Value) {
    (k.to_string(), Value::scalar(v.to_string()))
}

fn reply_fields(r: &Reply, m: &mut Vec<(String, Value)>) {
    m.push(s("id", r.id));
    match &r.result {
        Ok(p) => {
            m.push(s("status", "ok"));
            if let Some(p) = p {
                m.push(("payload".into(), p.clone()));
            }
        }
        Err((c, msg)) => {
            m.push(s("status", "error"));
            m.push(s("code", c.as_str()));
            m.push(s("message", msg));
        }
    }
}

impl Message {
    /// The message as a wire YAML value.
    pub(crate) fn to_value(&self) -> Value {
        let mut m: Vec<(String, Value)> = Vec::new();
        let opt = |m: &mut Vec<(String, Value)>, k: &str, v: &Option<u64>| {
            if let Some(v) = v {
                m.push(s(k, v));
            }
        };
        match self {
            Message::Session(x) => return x.to_value(),
            Message::Claim {
                id,
                datastore,
                path,
                priority,
                on_lost,
            } => {
                m.push(s("type", "claim"));
                opt(&mut m, "id", id);
                m.push(s("datastore", datastore));
                m.push(s("path", path));
                m.push(s("priority", priority));
                m.push(s("on_lost", on_lost.as_str()));
            }
            Message::Unclaim {
                id,
                datastore,
                path,
            } => {
                m.push(s("type", "unclaim"));
                opt(&mut m, "id", id);
                m.push(s("datastore", datastore));
                m.push(s("path", path));
            }
            Message::State {
                id,
                ack,
                datastore,
                path,
                op,
                payload,
                sub,
                ignore,
            } => {
                m.push(s("type", "state"));
                opt(&mut m, "id", id);
                if *ack == Ack::End2End {
                    m.push(s("ack", "end2end"));
                }
                opt(&mut m, "sub", sub);
                m.push(s("datastore", datastore));
                m.push(s("path", path));
                if *op == Op::Delete {
                    m.push(s("op", "delete"));
                }
                if *ignore {
                    m.push(s("on_not_owner", "ignore"));
                }
                if let Some(p) = payload {
                    m.push(("payload".into(), p.clone()));
                }
            }
            Message::Stale {
                datastore,
                path,
                sub,
            } => {
                m.push(s("type", "stale"));
                m.push(s("sub", sub));
                m.push(s("datastore", datastore));
                m.push(s("path", path));
            }
            Message::Event {
                id,
                datastore,
                path,
                payload,
                sub,
            } => {
                m.push(s("type", "event"));
                opt(&mut m, "id", id);
                opt(&mut m, "sub", sub);
                m.push(s("datastore", datastore));
                m.push(s("path", path));
                if let Some(p) = payload {
                    m.push(("payload".into(), p.clone()));
                }
            }
            Message::Subscribe {
                id,
                datastore,
                path,
                initial,
            } => {
                m.push(s("type", "subscribe"));
                m.push(s("id", id));
                m.push(s("datastore", datastore));
                m.push(s("path", path));
                if !initial {
                    m.push(s("initial", "false"));
                }
            }
            Message::Unsubscribe { id, sub } => {
                m.push(s("type", "unsubscribe"));
                opt(&mut m, "id", id);
                m.push(s("sub", sub));
            }
            Message::Synced { sub } => {
                m.push(s("type", "synced"));
                m.push(s("sub", sub));
            }
            Message::Request {
                id,
                from,
                datastore,
                path,
                timeout_ms,
                payload,
            } => {
                m.push(s("type", "request"));
                m.push(s("id", id));
                if let Some(f) = from {
                    m.push(s("from", f));
                }
                m.push(s("datastore", datastore));
                m.push(s("path", path));
                opt(&mut m, "timeout_ms", timeout_ms);
                if let Some(p) = payload {
                    m.push(("payload".into(), p.clone()));
                }
            }
            Message::Response { to, reply, stale } => {
                m.push(s("type", "response"));
                if let Some(t) = to {
                    m.push(s("to", t));
                }
                reply_fields(reply, &mut m);
                if !stale.is_empty() {
                    let l = stale.iter().map(|p| Value::Scalar(p.clone())).collect();
                    m.push(("stale".into(), Value::List(l)));
                }
            }
            Message::Get {
                id,
                datastore,
                path,
            } => {
                m.push(s("type", "get"));
                m.push(s("id", id));
                m.push(s("datastore", datastore));
                m.push(s("path", path));
            }
            Message::Ack(reply) => {
                m.push(s("type", "ack"));
                reply_fields(reply, &mut m);
            }
            Message::Cancel { id, from } => {
                m.push(s("type", "cancel"));
                m.push(s("id", id));
                if let Some(f) = from {
                    m.push(s("from", f));
                }
            }
            Message::Peers { id, name } => {
                m.push(s("type", "peers"));
                m.push(s("id", id));
                if let Some(n) = name {
                    m.push(s("name", n));
                }
            }
        }
        Value::Map(m)
    }

    /// The message as wire YAML bytes, ready to queue on a channel.
    pub(crate) fn to_bytes(&self) -> std::sync::Arc<[u8]> {
        wire::emit(&self.to_value()).into_bytes().into()
    }

    /// Read a message. A `type` that is none of the known ones gives
    /// `unknown_type`; the session messages are read too.
    pub(crate) fn from_text(text: &str, limits: &Limits) -> Result<Message, Invalid> {
        let v = wire::parse(text, limits).map_err(|e| Invalid {
            code: super::session::ErrorCode::BadRequest,
            message: e.to_string(),
        })?;
        Message::from_value(&v)
    }

    pub(crate) fn from_value(v: &Value) -> Result<Message, Invalid> {
        use super::session::ErrorCode;
        let ty = v
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Invalid {
                code: ErrorCode::BadRequest,
                message: "`type` is missing".into(),
            })?;
        const OURS: [&str; 14] = [
            "claim",
            "unclaim",
            "state",
            "stale",
            "event",
            "subscribe",
            "unsubscribe",
            "synced",
            "request",
            "response",
            "ack",
            "cancel",
            "peers",
            "get",
        ];
        if OURS.contains(&ty) {
            message_from(ty, v).map_err(|message| Invalid {
                code: ErrorCode::BadRequest,
                message,
            })
        } else {
            Session::from_value(v).map(Message::Session)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::session::ErrorCode;

    fn doc() -> Value {
        Value::Map(vec![
            ("speed".into(), Value::scalar("50")),
            (
                "modes".into(),
                Value::List(vec![Value::scalar("auto"), Value::scalar("a: b")]),
            ),
        ])
    }

    fn all() -> Vec<Message> {
        vec![
            Message::Claim {
                id: Some(1),
                datastore: "main".into(),
                path: "/system/fan".into(),
                priority: -3,
                on_lost: OnLost::Remove,
            },
            Message::Unclaim {
                id: None,
                datastore: "main".into(),
                path: "/system/fan".into(),
            },
            Message::State {
                id: Some(2),
                ack: Ack::End2End,
                datastore: "main".into(),
                path: "/system/fan".into(),
                op: Op::Merge,
                payload: Some(doc()),
                sub: None,
                ignore: true,
            },
            Message::State {
                id: None,
                ack: Ack::Back2Back,
                datastore: "main".into(),
                path: "/system".into(),
                op: Op::Delete,
                payload: None,
                sub: Some(9),
                ignore: false,
            },
            Message::Stale {
                datastore: "main".into(),
                path: "/a".into(),
                sub: 4,
            },
            Message::Event {
                id: None,
                datastore: "main".into(),
                path: "/e".into(),
                payload: Some(Value::scalar("x")),
                sub: Some(1),
            },
            Message::Subscribe {
                id: 5,
                datastore: "main".into(),
                path: "/a/**".into(),
                initial: false,
            },
            Message::Unsubscribe {
                id: Some(6),
                sub: 5,
            },
            Message::Synced { sub: 5 },
            Message::Request {
                id: 7,
                from: Some("a.1234".into()),
                datastore: "main".into(),
                path: "/system/fan".into(),
                timeout_ms: Some(4990),
                payload: Some(doc()),
            },
            Message::Response {
                stale: Vec::new(),
                to: Some("a.1234".into()),
                reply: Reply {
                    id: 7,
                    response: true,
                    result: Ok(Some(doc())),
                },
            },
            Message::Response {
                stale: Vec::new(),
                to: None,
                reply: Reply {
                    id: 7,
                    response: true,
                    result: Err((Code::Timeout, "no answer in 5000 ms".into())),
                },
            },
            Message::Ack(Reply {
                id: 2,
                response: false,
                result: Ok(None),
            }),
            Message::Get {
                id: 9,
                datastore: "main".into(),
                path: "/system".into(),
            },
            Message::Response {
                stale: vec!["/a".into(), "/b/c".into()],
                to: None,
                reply: Reply {
                    id: 9,
                    response: true,
                    result: Ok(None),
                },
            },
            Message::Cancel { id: 7, from: None },
            Message::Peers {
                id: 8,
                name: Some("fan".into()),
            },
            Message::Session(Session::Ping { mid: Some(3) }),
        ]
    }

    #[test]
    fn every_message_survives_writing_and_reading() {
        for m in all() {
            let text = wire::emit(&m.to_value());
            assert_eq!(
                Message::from_text(&text, &Limits::default()).unwrap(),
                m,
                "{text}"
            );
        }
    }

    fn read(t: &str) -> Result<Message, Invalid> {
        Message::from_text(t, &Limits::default())
    }

    #[test]
    fn bad_fields_are_refused_with_bad_request() {
        for t in [
            "type: claim\ndatastore: main\n",
            "type: claim\ndatastore: main\npath: /a\npriority: high\n",
            "type: claim\ndatastore: main\npath: /a\non_lost: forget\n",
            "type: state\ndatastore: main\npath: /a\nop: erase\n",
            "type: state\ndatastore: main\npath: /a\nack: none\n",
            "type: state\ndatastore: main\npath: /a\non_not_owner: shout\n",
            "type: state\ndatastore: main\npath: /a\nid: x\n",
            "type: subscribe\ndatastore: main\npath: /a\n",
            "type: subscribe\nid: 1\ndatastore: main\npath: /a\ninitial: maybe\n",
            "type: request\nid: -1\ndatastore: main\npath: /a\n",
            "type: request\nid: 1\ndatastore: main\npath: /a\ntimeout_ms: soon\n",
            "type: response\nid: 1\nstatus: fine\n",
            "type: response\nid: 1\nstatus: error\ncode: whoops\n",
            "type: ack\nstatus: ok\n",
            "type: cancel\n",
            "type: get\ndatastore: main\npath: /a\n",
            "type: get\nid: 1\ndatastore: main\n",
            "type: response\nid: 1\nstatus: ok\nstale: /a\n",
            "type: response\nid: 1\nstatus: ok\nstale: [{a: b}]\n",
            "type: peers\nid: 1\nname: [a]\n",
        ] {
            assert_eq!(read(t).unwrap_err().code, ErrorCode::BadRequest, "{t}");
        }
    }

    #[test]
    fn unknown_types_and_session_messages_go_to_the_session_reader() {
        assert_eq!(
            read("type: dance\n").unwrap_err().code,
            ErrorCode::UnknownType
        );
        assert!(matches!(
            read("type: ping\n").unwrap(),
            Message::Session(Session::Ping { .. })
        ));
        assert_eq!(read("type: hello\n").unwrap_err().code, ErrorCode::BadHello);
    }

    #[test]
    fn error_codes_are_written_and_read_by_name() {
        for c in [
            Code::BadRequest,
            Code::NoOwner,
            Code::OwnerLost,
            Code::Timeout,
            Code::ConnectionLost,
            Code::NotOwner,
            Code::Denied,
            Code::Invalid,
            Code::Busy,
            Code::UnknownType,
        ] {
            assert_eq!(Code::parse(c.as_str()), Some(c));
        }
        assert_eq!(Code::parse("nope"), None);
    }
}
