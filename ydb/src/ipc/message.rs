//! The message layer (docs/ipc-design.md, "Messages"): `request`, `reply` and `notify`,
//! written and read as wire YAML. The field `op` of a request belongs to the operation
//! layer, [`super::op`].
//!
//! The session messages (`hello`, `welcome`, `error`, `ping`) are in
//! [`super::session`]; [`Message::from_text`] reads those too.

use super::op::{flag, num, opt_num, opt_text, s, Operation, OwnerState};
use super::session::{Invalid, Session};
use super::wire::{self, Limits, Value};
use crate::error::{of_code, ErrorDetail, Layer};

/// Error codes of `status: error` replies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Code {
    BadRequest,
    /// The start of the datastore is not complete (docs/hub-config-design.md).
    NotReady,
    /// The message is readable, but a value in it does not fit the request.
    BadValue,
    NoOwner,
    OwnerLost,
    Timeout,
    ConnectionLost,
    NotOwner,
    Denied,
    Invalid,
    /// A `create` found that the data exists.
    Exists,
    /// The data that the request needs does not exist.
    Missing,
    Busy,
    UnknownType,
    UnknownOp,
    /// The lock is not free, or the peer does not hold it (RFC 6241 `lock-denied`).
    LockDenied,
    /// Another peer holds the lock of the datastore, or the owners examine or apply
    /// another change of it (RFC 6241 `in-use`). Only the lock gives the app tag `locked`.
    InUse,
    /// The datastore changed since the version that an `edit` names.
    VersionMismatch,
    /// The owner has no handler for the call or the refresh (docs/callback-design.md).
    NoHandler,
}

impl Code {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Code::BadRequest => "bad_request",
            Code::BadValue => "bad_value",
            Code::NotReady => "not_ready",
            Code::NoOwner => "no_owner",
            Code::OwnerLost => "owner_lost",
            Code::Timeout => "timeout",
            Code::ConnectionLost => "connection_lost",
            Code::NotOwner => "not_owner",
            Code::Denied => "denied",
            Code::Invalid => "invalid",
            Code::Exists => "exists",
            Code::Missing => "missing",
            Code::Busy => "busy",
            Code::UnknownType => "unknown_type",
            Code::UnknownOp => "unknown_op",
            Code::LockDenied => "lock_denied",
            Code::InUse => "in_use",
            Code::VersionMismatch => "version_mismatch",
            Code::NoHandler => "no_handler",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Code> {
        [
            Code::BadRequest,
            Code::BadValue,
            Code::NotReady,
            Code::NoOwner,
            Code::OwnerLost,
            Code::Timeout,
            Code::ConnectionLost,
            Code::NotOwner,
            Code::Denied,
            Code::Invalid,
            Code::Exists,
            Code::Missing,
            Code::Busy,
            Code::UnknownType,
            Code::UnknownOp,
            Code::LockDenied,
            Code::InUse,
            Code::VersionMismatch,
            Code::NoHandler,
        ]
        .into_iter()
        .find(|c| c.as_str() == s)
    }
}

/// Why the hub refuses a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Fault {
    pub code: Code,
    pub message: String,
    pub detail: Option<Box<ErrorDetail>>,
}

impl From<(Code, String)> for Fault {
    fn from((code, message): (Code, String)) -> Fault {
        Fault {
            code,
            message,
            detail: None,
        }
    }
}

impl From<Fault> for crate::error::ErrorEntry {
    fn from(f: Fault) -> crate::error::ErrorEntry {
        crate::error::ErrorEntry {
            code: f.code.as_str().to_owned(),
            message: f.message,
            detail: f.detail.map(|d| *d).unwrap_or_default(),
        }
    }
}

/// The detail of a refusal with the layer and the tag that each error reply has
/// (docs/errors.md).
pub(crate) fn complete(code: Code, detail: Option<Box<ErrorDetail>>) -> Box<ErrorDetail> {
    let mut d = detail.unwrap_or_default();
    let (layer, tag) = of_code(code.as_str());
    d.layer.get_or_insert(layer);
    d.error_tag.get_or_insert_with(|| tag.to_owned());
    d
}

fn detail_from(v: &Value) -> Result<Option<Box<ErrorDetail>>, String> {
    let layer = match opt_text(v, "layer")? {
        Some(l) => Some(Layer::parse(&l).ok_or_else(|| format!("unknown layer `{l}`"))?),
        None => None,
    };
    let mut d = ErrorDetail {
        layer,
        error_tag: opt_text(v, "error_tag")?,
        error_app_tag: opt_text(v, "error_app_tag")?,
        error_path: opt_text(v, "error_path")?,
        error_info: Vec::new(),
    };
    if let Some(l) = v.get("error_info") {
        for e in l.as_list().ok_or("`error_info` must be a list")? {
            let name = opt_text(e, "name")?.ok_or("`error_info` needs a `name`")?;
            let value = opt_text(e, "value")?.ok_or("`error_info` needs a `value`")?;
            d.error_info.push((name, value));
        }
    }
    Ok((d != ErrorDetail::default()).then(|| Box::new(d)))
}

/// One entry of `errors` or of `warnings`: the fields of an error (docs/errors.md).
fn entry_value(code: Code, message: &str, detail: Option<&ErrorDetail>) -> Value {
    let mut m = vec![s("code", code.as_str()), s("message", message)];
    if let Some(d) = detail {
        write_detail(&mut m, d);
    }
    Value::Map(m)
}

/// The entries of the list `key` of `v`. No list is no entry.
fn entries_from(v: &Value, key: &str) -> Result<Vec<Fault>, String> {
    let Some(list) = v.get(key) else {
        return Ok(Vec::new());
    };
    let list = list
        .as_list()
        .ok_or_else(|| format!("`{key}` must be a list"))?;
    let entry = |e: &Value| -> Result<Fault, String> {
        if !matches!(e, Value::Map(_)) {
            return Err(format!("an entry of `{key}` must be a mapping"));
        }
        let c = opt_text(e, "code")?.ok_or("`code` is missing")?;
        Ok(Fault {
            code: Code::parse(&c).ok_or_else(|| format!("unknown error code `{c}`"))?,
            message: opt_text(e, "message")?.unwrap_or_default(),
            detail: detail_from(e)?,
        })
    };
    list.iter().map(entry).collect()
}

/// The first entry of `errors` of `v`. With the key, the list has one entry at least.
fn error_from(v: &Value) -> Result<Option<Fault>, String> {
    let mut all = entries_from(v, "errors")?;
    match (v.get("errors"), all.is_empty()) {
        (None, _) => Ok(None),
        (Some(_), true) => Err("`errors` has no entry".into()),
        (Some(_), false) => Ok(Some(all.swap_remove(0))),
    }
}

/// The answer to a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    pub id: u64,
    pub result: Result<Option<Value>, (Code, String)>,
    /// With an error: which constraint failed and where.
    pub detail: Option<Box<ErrorDetail>>,
    /// In the answer to `get`: the stale paths that touch the content.
    pub stale: Vec<String>,
    /// In the answer to `get`: the version of the datastore.
    pub version: Option<String>,
    /// In the answer to `get`: the paths whose owner did not give fresh data
    /// (docs/pull-read-design.md).
    pub unrefreshed: Vec<String>,
    /// What the hub found and did not refuse, with `status: ok`
    /// (docs/owner-edit-design.md).
    pub warnings: Vec<Fault>,
    /// In the answer to `get` with `metadata: true`.
    pub metadata: Option<Box<NodeMetadata>>,
}

/// What the hub knows about the nodes of a read, beside their data
/// (docs/node-metadata-design.md).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeMetadata {
    /// The times of the nodes at the path and below it. A node without an entry has the
    /// time of the node above it.
    pub modified: Vec<Modified>,
    /// The owners of the path, then those of a path below it.
    pub owners: Vec<NodeOwner>,
}

/// When a node changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Modified {
    /// The path of the node.
    pub path: String,
    /// The clock of the hub in milliseconds since 1970-01-01 UTC. `None`: the node never
    /// changed.
    pub time_ms: Option<u64>,
}

/// The owner of a path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeOwner {
    /// The path of the registration, which can be a pattern.
    pub path: String,
    /// The name of the peer.
    pub name: String,
    /// The group of the registration.
    pub group: Option<String>,
    /// The peer is not there.
    pub lost: bool,
}

impl NodeMetadata {
    fn read(v: &Value) -> Result<Option<Box<NodeMetadata>>, String> {
        let (Some(modified), Some(owners)) = (v.get("modified"), v.get("owners")) else {
            return Ok(None);
        };
        let text = |e: &Value, k: &str| opt_text(e, k)?.ok_or_else(|| format!("`{k}` is missing"));
        let time = |e: &Value| {
            let (path, time_ms) = (text(e, "path")?, opt_num(e, "time")?);
            Ok::<_, String>(Modified { path, time_ms })
        };
        let owner = |e: &Value| {
            Ok::<_, String>(NodeOwner {
                path: text(e, "path")?,
                name: text(e, "name")?,
                group: opt_text(e, "group")?,
                lost: flag(e, "lost")?.unwrap_or(false),
            })
        };
        let modified = modified.as_list().ok_or("`modified` must be a list")?;
        let owners = owners.as_list().ok_or("`owners` must be a list")?;
        Ok(Some(Box::new(NodeMetadata {
            modified: modified.iter().map(time).collect::<Result<_, _>>()?,
            owners: owners.iter().map(owner).collect::<Result<_, _>>()?,
        })))
    }

    fn write(&self, m: &mut Vec<(String, Value)>) {
        let time = |t: &Modified| {
            let mut e = vec![s("path", &t.path)];
            e.extend(t.time_ms.map(|ms| s("time", ms)));
            Value::Map(e)
        };
        let owner = |o: &NodeOwner| {
            let mut e = vec![s("path", &o.path), s("name", &o.name)];
            e.extend(o.group.as_ref().map(|g| s("group", g)));
            e.extend(o.lost.then(|| s("lost", true)));
            Value::Map(e)
        };
        let times = self.modified.iter().map(time).collect();
        let owners = self.owners.iter().map(owner).collect();
        m.push(("modified".into(), Value::List(times)));
        m.push(("owners".into(), Value::List(owners)));
    }
}

/// What the hub tells a subscriber.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// The content at `path` changed; also the initial content.
    Change {
        datastore: String,
        path: String,
        delete: bool,
        payload: Option<Value>,
        /// The message is a part of a change, and the next part comes after it
        /// (docs/ipc-design.md, "Content in parts").
        more: bool,
        /// Why the content changed. Only a subscriber with `loads` gets another cause than
        /// `Request` (docs/storage-peer-design.md).
        cause: Cause,
    },
    /// The owner sent an event.
    Event {
        datastore: String,
        path: String,
        payload: Option<Value>,
    },
    /// The node and what is below it is marked stale.
    Stale { datastore: String, path: String },
    /// The initial content of the subscription is complete.
    Synced,
    /// The subset of the schema for the pattern of the subscription
    /// (docs/peer-schema-design.md). Without `nodes`, the peer has the subset of this digest.
    /// With `more`, the message has a part of the nodes, and the next part comes after it.
    Schema {
        digest: String,
        nodes: Option<Value>,
        more: bool,
    },
    /// The state of the owner of a registration at its path (docs/write-rule-design.md).
    Owner {
        datastore: String,
        path: String,
        state: OwnerState,
    },
    /// The hub handled the answer of an owner to a load (docs/owner-load-design.md).
    /// With `error`, the datastore did not change. Each warning is an error of the check
    /// of the whole datastore after the load.
    Loaded {
        datastore: String,
        error: Option<Fault>,
        warnings: Vec<Fault>,
    },
    /// The first load of an owner registration is in the datastore.
    OwnerLoaded {
        datastore: String,
        paths: Vec<String>,
        /// The clock of the hub at the load.
        time_ms: u64,
    },
    /// The start of the datastore is complete (docs/hub-config-design.md).
    Ready {
        datastore: String,
        /// A new value for each run of the hub.
        run: String,
        /// What did not come in the time.
        missing: Vec<Missing>,
    },
}

/// Why the content of a datastore changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cause {
    /// A peer asked for it, or an owner gave it at a read.
    #[default]
    Request,
    /// The first data of an owner after it registered.
    Load,
    /// The owner is lost.
    Lost,
}

/// A program of the list of the hub that did not come before the end of the start
/// (docs/hub-config-design.md).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    /// The group of the owner, or the name of the storage peer.
    pub name: String,
    /// The path that no owner of the group loaded. `None` for the storage peer.
    pub path: Option<String>,
}

/// A message after the handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Message {
    Session(Session),
    /// Peer to hub; hub to the owner of a path for `call` and `cancel`.
    Request {
        id: Option<u64>,
        /// The requester's peer id. Only the hub writes it.
        from: Option<String>,
        op: Operation,
    },
    /// Owner to hub: `to` is the requester. Hub to requester: no `to`.
    Reply {
        to: Option<String>,
        reply: Reply,
    },
    /// Hub to peer, for the registration `reg`.
    Notify {
        reg: u64,
        notice: Notice,
    },
}

fn write_detail(m: &mut Vec<(String, Value)>, d: &ErrorDetail) {
    if let Some(l) = d.layer {
        m.push(("layer".into(), Value::scalar(l.as_str())));
    }
    for (key, value) in [
        ("error_tag", &d.error_tag),
        ("error_app_tag", &d.error_app_tag),
        ("error_path", &d.error_path),
    ] {
        if let Some(v) = value {
            m.push(s(key, v));
        }
    }
    if !d.error_info.is_empty() {
        let l = d
            .error_info
            .iter()
            .map(|(n, v)| Value::Map(vec![s("name", n), s("value", v)]));
        m.push(("error_info".into(), Value::List(l.collect())));
    }
}

fn reply_from(v: &Value) -> Result<Reply, String> {
    let id = num(v, "id")?;
    let (result, detail) = match (opt_text(v, "status")?.as_deref(), error_from(v)?) {
        (Some("ok"), None) => (Ok(v.get("payload").cloned()), None),
        (Some("ok"), Some(_)) => return Err("a reply with `status: ok` has no `errors`".into()),
        (Some("error"), Some(e)) => (Err((e.code, e.message)), e.detail),
        (Some("error"), None) => return Err("`errors` is missing".into()),
        _ => return Err("`status` must be ok or error".into()),
    };
    let warnings = entries_from(v, "warnings")?;
    if result.is_err() && !warnings.is_empty() {
        return Err("a reply with `status: error` has no `warnings`".into());
    }
    let stale = match v.get("stale") {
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
    };
    let unrefreshed = match v.get("unrefreshed") {
        None => Vec::new(),
        Some(l) => l
            .as_list()
            .ok_or("`unrefreshed` must be a list of paths")?
            .iter()
            .map(|p| {
                p.as_str()
                    .map(str::to_owned)
                    .ok_or("`unrefreshed` must be a list of paths")
            })
            .collect::<Result<_, _>>()?,
    };
    Ok(Reply {
        id,
        result,
        stale,
        version: opt_text(v, "version")?,
        detail,
        unrefreshed,
        warnings,
        metadata: NodeMetadata::read(v)?,
    })
}

/// The field `more` of a `notify`: the message has a part, and the next part comes after
/// it. A message without the field `with` has no part.
fn more(v: &Value, with: &str) -> Result<bool, String> {
    match v.get("more").map(Value::as_str) {
        None | Some(Some("false")) => Ok(false),
        Some(Some("true")) if v.get(with).is_some() => Ok(true),
        Some(Some("true")) => Err(format!("`more` needs `{with}`")),
        Some(_) => Err("`more` is not `true` or `false`".into()),
    }
}

/// The texts of the list `key`.
fn texts(v: &Value, key: &str) -> Result<Vec<String>, String> {
    let list = v.get(key).and_then(Value::as_list);
    let texts = list.and_then(|l| l.iter().map(|t| t.as_str().map(str::to_owned)).collect());
    texts.ok_or_else(|| format!("`{key}` is not a list of texts"))
}

fn notice_from(v: &Value) -> Result<Notice, String> {
    let need = |k: &str| opt_text(v, k)?.ok_or_else(|| format!("`{k}` is missing"));
    let payload = || v.get("payload").cloned();
    Ok(match need("kind")?.as_str() {
        "change" => Notice::Change {
            datastore: need("datastore")?,
            path: need("path")?,
            delete: match need("edit")?.as_str() {
                "merge" => false,
                "delete" => true,
                o => return Err(format!("`edit` is merge or delete, not `{o}`")),
            },
            payload: payload(),
            // a delete has no payload
            more: match need("edit")?.as_str() {
                "delete" => more(v, "path")?,
                _ => more(v, "payload")?,
            },
            cause: match opt_text(v, "cause")?.as_deref() {
                None => Cause::Request,
                Some("load") => Cause::Load,
                Some("lost") => Cause::Lost,
                Some(o) => return Err(format!("`cause` is load or lost, not `{o}`")),
            },
        },
        "event" => Notice::Event {
            datastore: need("datastore")?,
            path: need("path")?,
            payload: payload(),
        },
        "stale" => Notice::Stale {
            datastore: need("datastore")?,
            path: need("path")?,
        },
        "synced" => Notice::Synced,
        "schema" => Notice::Schema {
            digest: need("digest")?,
            nodes: match v.get("nodes") {
                None => None,
                Some(nodes @ Value::List(_)) => Some(nodes.clone()),
                Some(_) => return Err("`nodes` is not a list".into()),
            },
            more: more(v, "nodes")?,
        },
        "loaded" => Notice::Loaded {
            datastore: need("datastore")?,
            // a `code` beside the fields of the notice is not read as "no error"
            error: match v.get("code") {
                Some(_) => return Err("the error of `loaded` is in `errors`".into()),
                None => error_from(v)?,
            },
            warnings: entries_from(v, "warnings")?,
        },
        "owner_loaded" => Notice::OwnerLoaded {
            datastore: need("datastore")?,
            paths: texts(v, "paths")?,
            time_ms: need("time_ms")?
                .parse()
                .map_err(|_| "`time_ms` is not a number")?,
        },
        "ready" => Notice::Ready {
            datastore: need("datastore")?,
            run: need("run")?,
            missing: match v.get("missing") {
                None => Vec::new(),
                Some(Value::List(l)) => l
                    .iter()
                    .map(|m| {
                        Ok(Missing {
                            name: opt_text(m, "name")?.ok_or("`name` is missing")?,
                            path: opt_text(m, "path")?,
                        })
                    })
                    .collect::<Result<_, String>>()?,
                Some(_) => return Err("`missing` is not a list".into()),
            },
        },
        "owner" => Notice::Owner {
            datastore: need("datastore")?,
            path: need("path")?,
            state: match need("state")?.as_str() {
                "first" => OwnerState::First,
                "waiting" => OwnerState::Waiting,
                o => return Err(format!("`state` is first or waiting, not `{o}`")),
            },
        },
        o => {
            return Err(format!(
                "`kind` is change, event, stale, synced, schema, loaded, owner, owner_loaded or \
                 ready, not `{o}`"
            ))
        }
    })
}

fn message_from(ty: &str, v: &Value) -> Result<Message, String> {
    Ok(match ty {
        "request" => {
            let id = opt_num(v, "id")?;
            Message::Request {
                id,
                from: opt_text(v, "from")?,
                op: Operation::read(v, id)?,
            }
        }
        "reply" => Message::Reply {
            to: opt_text(v, "to")?,
            reply: reply_from(v)?,
        },
        _ => Message::Notify {
            reg: num(v, "reg")?,
            notice: notice_from(v)?,
        },
    })
}

impl Message {
    /// The message as a wire YAML value.
    pub(crate) fn to_value(&self) -> Value {
        let mut m: Vec<(String, Value)> = Vec::new();
        let at = |m: &mut Vec<(String, Value)>, datastore: &str, path: &str| {
            m.push(s("datastore", datastore));
            m.push(s("path", path));
        };
        let body = |m: &mut Vec<(String, Value)>, p: &Option<Value>| {
            if let Some(p) = p {
                m.push(("payload".into(), p.clone()));
            }
        };
        match self {
            Message::Session(x) => return x.to_value(),
            Message::Request { id, from, op } => {
                m.push(s("type", "request"));
                if let Some(id) = id {
                    m.push(s("id", id));
                }
                if let Some(f) = from {
                    m.push(s("from", f));
                }
                m.push(s("op", op.name()));
                op.write(&mut m);
            }
            Message::Reply { to, reply } => {
                m.push(s("type", "reply"));
                if let Some(t) = to {
                    m.push(s("to", t));
                }
                m.push(s("id", reply.id));
                match &reply.result {
                    Ok(p) => {
                        m.push(s("status", "ok"));
                        body(&mut m, p);
                    }
                    Err((c, msg)) => {
                        m.push(s("status", "error"));
                        let entry = entry_value(*c, msg, reply.detail.as_deref());
                        m.push(("errors".into(), Value::List(vec![entry])));
                    }
                }
                if let Some(v) = &reply.version {
                    m.push(s("version", v));
                }
                if !reply.stale.is_empty() {
                    let l = reply.stale.iter().map(|p| Value::Scalar(p.clone()));
                    m.push(("stale".into(), Value::List(l.collect())));
                }
                if !reply.unrefreshed.is_empty() {
                    let l = reply.unrefreshed.iter().map(|p| Value::Scalar(p.clone()));
                    m.push(("unrefreshed".into(), Value::List(l.collect())));
                }
                if !reply.warnings.is_empty() {
                    let entry = |w: &Fault| entry_value(w.code, &w.message, w.detail.as_deref());
                    let l = reply.warnings.iter().map(entry);
                    m.push(("warnings".into(), Value::List(l.collect())));
                }
                if let Some(metadata) = &reply.metadata {
                    metadata.write(&mut m);
                }
            }
            Message::Notify { reg, notice } => {
                m.push(s("type", "notify"));
                m.push(s("reg", reg));
                match notice {
                    Notice::Change {
                        datastore,
                        path,
                        delete,
                        payload,
                        more,
                        cause,
                    } => {
                        m.push(s("kind", "change"));
                        m.push(s("edit", if *delete { "delete" } else { "merge" }));
                        at(&mut m, datastore, path);
                        if *more {
                            m.push(s("more", "true"));
                        }
                        match cause {
                            Cause::Request => {}
                            Cause::Load => m.push(s("cause", "load")),
                            Cause::Lost => m.push(s("cause", "lost")),
                        }
                        body(&mut m, payload);
                    }
                    Notice::Event {
                        datastore,
                        path,
                        payload,
                    } => {
                        m.push(s("kind", "event"));
                        at(&mut m, datastore, path);
                        body(&mut m, payload);
                    }
                    Notice::Stale { datastore, path } => {
                        m.push(s("kind", "stale"));
                        at(&mut m, datastore, path);
                    }
                    Notice::Synced => m.push(s("kind", "synced")),
                    Notice::Schema {
                        digest,
                        nodes,
                        more,
                    } => {
                        m.push(s("kind", "schema"));
                        m.push(s("digest", digest));
                        if *more {
                            m.push(s("more", "true"));
                        }
                        if let Some(nodes) = nodes {
                            m.push(("nodes".into(), nodes.clone()));
                        }
                    }
                    Notice::Owner {
                        datastore,
                        path,
                        state,
                    } => {
                        m.push(s("kind", "owner"));
                        at(&mut m, datastore, path);
                        m.push(s("state", state.as_str()));
                    }
                    Notice::OwnerLoaded {
                        datastore,
                        paths,
                        time_ms,
                    } => {
                        m.push(s("kind", "owner_loaded"));
                        m.push(s("datastore", datastore));
                        let l = paths.iter().map(Value::scalar).collect();
                        m.push(("paths".into(), Value::List(l)));
                        m.push(s("time_ms", time_ms));
                    }
                    Notice::Ready {
                        datastore,
                        run,
                        missing,
                    } => {
                        m.push(s("kind", "ready"));
                        m.push(s("datastore", datastore));
                        m.push(s("run", run));
                        let one = |x: &Missing| {
                            let mut m = vec![s("name", &x.name)];
                            m.extend(x.path.as_ref().map(|p| s("path", p)));
                            Value::Map(m)
                        };
                        if !missing.is_empty() {
                            let l = missing.iter().map(one).collect();
                            m.push(("missing".into(), Value::List(l)));
                        }
                    }
                    Notice::Loaded {
                        datastore,
                        error,
                        warnings,
                    } => {
                        m.push(s("kind", "loaded"));
                        m.push(s("datastore", datastore));
                        let entry =
                            |f: &Fault| entry_value(f.code, &f.message, f.detail.as_deref());
                        if let Some(e) = error {
                            m.push(("errors".into(), Value::List(vec![entry(e)])));
                        }
                        if !warnings.is_empty() {
                            let l = warnings.iter().map(entry).collect();
                            m.push(("warnings".into(), Value::List(l)));
                        }
                    }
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
    /// True if a payload has a tag, and the message is not an edit and no reply. A reply
    /// to a load can have the tag of a list, and the hub knows which reply that is.
    pub(crate) fn has_tag_outside_edit(&self) -> bool {
        let tagged = |v: &Option<Value>| v.as_ref().is_some_and(Value::has_tag);
        match self {
            Message::Request {
                op: Operation::Call { payload, .. } | Operation::Event { payload, .. },
                ..
            } => tagged(payload),
            _ => false,
        }
    }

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
        const OURS: [&str; 3] = ["request", "reply", "notify"];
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
    use crate::ipc::op::{Ack, Change, EditKind};
    use crate::ipc::op::{Difference, DifferenceOp};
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

    fn request(id: Option<u64>, op: Operation) -> Message {
        Message::Request { id, from: None, op }
    }

    fn all() -> Vec<Message> {
        let ds = || "main".to_owned();
        let p = |s: &str| s.to_owned();
        let change = |kind: EditKind, payload| Change {
            kind,
            path: "/system/fan".into(),
            payload,
        };
        let edit = |edits, ack, ignore| Operation::Edit {
            timeout_ms: None,
            before: ignore,
            if_version: None,
            datastore: "main".into(),
            edits,
            ack,
            ignore,
        };
        let reply = |to: Option<&str>, id, result, stale| Message::Reply {
            to: to.map(str::to_owned),
            reply: Reply {
                version: None,
                id,
                result,
                stale,
                detail: None,
                unrefreshed: Vec::new(),
                warnings: Vec::new(),
                metadata: None,
            },
        };
        let notify = |notice| Message::Notify { reg: 4, notice };
        vec![
            request(
                Some(2),
                edit(
                    vec![
                        change(EditKind::Merge, Some(doc())),
                        change(EditKind::Replace, Some(Value::scalar("1"))),
                        change(EditKind::Create, Some(Value::scalar("2"))),
                        change(EditKind::Delete, None),
                        change(EditKind::Remove, None),
                        change(EditKind::None, None),
                    ],
                    Ack::End2End,
                    true,
                ),
            ),
            request(None, edit(Vec::new(), Ack::Back2Back, false)),
            request(
                Some(8),
                Operation::ListPeers {
                    name: Some(p("fan")),
                },
            ),
            request(Some(10), Operation::GetLibrary),
            request(
                Some(11),
                Operation::GetModule {
                    name: p("ietf-interfaces"),
                    revision: Some(p("2018-02-20")),
                },
            ),
            request(
                Some(12),
                Operation::GetModule {
                    name: p("ietf-interfaces"),
                    revision: None,
                },
            ),
            request(
                Some(9),
                Operation::Get {
                    datastore: ds(),
                    path: p("/system"),
                    timeout_ms: None,
                    content: crate::ipc::op::Nodes::All,
                    metadata: false,
                },
            ),
            request(
                None,
                Operation::Event {
                    datastore: ds(),
                    path: p("/e"),
                    payload: Some(Value::scalar("x")),
                },
            ),
            Message::Request {
                id: Some(8),
                from: Some(p("hub")),
                op: Operation::OwnerGet {
                    reg: 3,
                    datastore: ds(),
                    paths: vec![p("/system"), p("/ports/port[name=*]")],
                    timeout_ms: 4000,
                    initial: true,
                },
            },
            Message::Request {
                id: Some(7),
                from: Some(p("a.1234")),
                op: Operation::Call {
                    reg: Some(3),
                    datastore: ds(),
                    path: p("/system/fan"),
                    timeout_ms: Some(4990),
                    payload: Some(doc()),
                },
            },
            request(None, Operation::Cancel { target: 7 }),
            request(
                Some(11),
                Operation::Get {
                    datastore: ds(),
                    path: p("/if"),
                    timeout_ms: Some(200),
                    content: crate::ipc::op::Nodes::State,
                    metadata: true,
                },
            ),
            Message::Request {
                id: Some(12),
                from: Some(p("hub.1")),
                op: Operation::OwnerGet {
                    reg: 4,
                    datastore: ds(),
                    paths: vec![p("/if/eth0")],
                    timeout_ms: 200,
                    initial: false,
                },
            },
            Message::Reply {
                to: None,
                reply: Reply {
                    version: Some(p("v1")),
                    id: 11,
                    result: Ok(None),
                    stale: Vec::new(),
                    detail: None,
                    unrefreshed: vec![p("/if/eth0"), p("/if/eth1")],
                    warnings: Vec::new(),
                    metadata: None,
                },
            },
            reply(Some("a.1234"), 7, Ok(Some(doc())), Vec::new()),
            reply(
                None,
                7,
                Err((Code::Timeout, "no answer in 5000 ms".into())),
                Vec::new(),
            ),
            reply(None, 9, Ok(None), vec![p("/a"), p("/b/c")]),
            notify(Notice::Change {
                datastore: ds(),
                path: p("/a"),
                delete: false,
                payload: Some(doc()),
                more: false,
                cause: Cause::Request,
            }),
            notify(Notice::Change {
                datastore: ds(),
                path: p("/a"),
                delete: false,
                payload: Some(doc()),
                more: true,
                cause: Cause::Request,
            }),
            notify(Notice::Change {
                datastore: ds(),
                path: p("/a"),
                delete: true,
                payload: None,
                more: true,
                cause: Cause::Request,
            }),
            notify(Notice::Event {
                datastore: ds(),
                path: p("/e"),
                payload: Some(Value::scalar("x")),
            }),
            notify(Notice::Stale {
                datastore: ds(),
                path: p("/a"),
            }),
            notify(Notice::Synced),
            notify(Notice::Change {
                datastore: ds(),
                path: p("/a"),
                delete: false,
                payload: Some(doc()),
                more: false,
                cause: Cause::Load,
            }),
            notify(Notice::Change {
                datastore: ds(),
                path: p("/a"),
                delete: true,
                payload: None,
                more: false,
                cause: Cause::Lost,
            }),
            notify(Notice::OwnerLoaded {
                datastore: ds(),
                paths: vec![p("/a"), p("/b")],
                time_ms: 1_798_194_126_000,
            }),
            notify(Notice::Ready {
                datastore: ds(),
                run: p("7f3a91c2"),
                missing: Vec::new(),
            }),
            notify(Notice::Ready {
                datastore: ds(),
                run: p("7f3a91c2"),
                missing: vec![
                    Missing {
                        name: p("ospfd"),
                        path: Some(p("/ospf")),
                    },
                    Missing {
                        name: p("store"),
                        path: None,
                    },
                ],
            }),
            notify(Notice::Loaded {
                datastore: ds(),
                error: None,
                warnings: vec![(Code::Invalid, p("a `must` is false")).into()],
            }),
            notify(Notice::Loaded {
                datastore: ds(),
                error: Some((Code::Invalid, p("a wrong type")).into()),
                warnings: vec![],
            }),
            notify(Notice::Schema {
                digest: p("5d41402abc4b2a76"),
                nodes: Some(Value::List(vec![doc()])),
                more: false,
            }),
            notify(Notice::Schema {
                digest: p("5d41402abc4b2a76"),
                nodes: Some(Value::List(vec![doc()])),
                more: true,
            }),
            notify(Notice::Schema {
                digest: p("5d41402abc4b2a76"),
                nodes: None,
                more: false,
            }),
            notify(Notice::Owner {
                datastore: ds(),
                path: p("/a"),
                state: OwnerState::Waiting,
            }),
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

    /// Read a message that can have tags, as a peer does.
    fn read_tagged(t: &str) -> Result<Message, Invalid> {
        Message::from_text(t, &Limits::default().with_owner_tags())
    }

    /// The field `edit` says how data changes, in a request and in a notification. It is
    /// always there.
    #[test]
    fn the_field_edit_says_how_data_changes() {
        let change = |delete| Message::Notify {
            reg: 1,
            notice: Notice::Change {
                datastore: "main".into(),
                path: "/a".into(),
                delete,
                payload: (!delete).then(|| Value::scalar("1")),
                more: false,
                cause: Cause::Request,
            },
        };
        for (delete, field) in [(false, "\nedit: merge\n"), (true, "\nedit: delete\n")] {
            let text = String::from_utf8(change(delete).to_bytes().to_vec()).unwrap();
            assert!(text.contains(field), "{text}");
        }
        let request = request(
            Some(1),
            Operation::Edit {
                timeout_ms: None,
                before: false,
                if_version: None,
                datastore: "main".into(),
                edits: vec![Change {
                    kind: EditKind::Remove,
                    path: "/a".into(),
                    payload: None,
                }],
                ack: Ack::Back2Back,
                ignore: false,
            },
        );
        let text = String::from_utf8(request.to_bytes().to_vec()).unwrap();
        assert!(text.contains("edit: remove"), "{text}");
        assert!(!text.contains("op: remove"), "{text}");
    }

    #[test]
    fn bad_fields_are_refused_with_bad_request() {
        for t in [
            "type: request\n",
            "type: request\nid: 1\nop: register\nreg: 1\nroles: [owner]\ndatastore: main\n",
            "type: request\nid: 1\nop: register\nreg: 1\nroles: [owner]\ndatastore: main\npath: /a\npriority: high\n",
            "type: request\nid: 1\nop: register\nreg: 1\nroles: [owner]\ndatastore: main\npath: /a\non_lost: forget\n",
            "type: request\nop: edit\ndatastore: main\nedits: []\nbefore: maybe\n",
            "type: request\nid: 1\nop: register\nreg: 1\nroles: [owner]\ndatastore: main\npath: /a\nrefresh_ms: soon\n",
            "type: request\nid: 1\nop: get\ndatastore: main\npath: /a\ntimeout_ms: -1\n",
            "type: request\nid: 1\nop: get\ndatastore: main\npath: /a\ncontent: some\n",
            "type: reply\nid: 1\nstatus: ok\nunrefreshed: /a\n",
            "type: reply\nid: 1\nstatus: ok\nunrefreshed: [[/a]]\n",
            "type: notify\nreg: 0\nkind: owner\ndatastore: main\npath: /a\n",
            "type: notify\nreg: 1\nkind: schema\ndigest: d1\nmore: true\n",
            "type: notify\nreg: 1\nkind: change\nedit: merge\ndatastore: main\npath: /a\nmore: true\n",
            "type: notify\nreg: 1\nkind: change\nedit: merge\ndatastore: main\npath: /a\nmore: 1\npayload: {a: 1}\n",
            "type: notify\nreg: 1\nkind: schema\ndigest: d1\nmore: some\nnodes: []\n",
            "type: request\nop: edit\ndatastore: main\n",
            "type: request\nop: edit\ndatastore: main\nedits: [{path: /a}]\n",
            "type: request\nop: edit\ndatastore: main\nedits: [{edit: erase, path: /a}]\n",
            "type: request\nop: edit\ndatastore: main\nedits: [{edit: merge}]\n",
            "type: request\nop: edit\ndatastore: main\nedits: [{op: delete, path: /a}]\n",
            "type: notify\nreg: 1\nkind: change\ndatastore: main\npath: /a\npayload: 1\n",
            "type: request\nop: edit\ndatastore: main\nedits: []\nack: none\n",
            "type: request\nop: edit\ndatastore: main\nedits: []\non_not_owner: shout\n",
            "type: request\nid: x\nop: edit\ndatastore: main\nedits: []\n",
            "type: request\nop: register\nreg: 1\nroles: [subscriber]\ndatastore: main\npath: /a\n",
            "type: request\nid: 1\nop: register\nreg: 1\nroles: [subscriber]\ndatastore: main\npath: /a\ninitial: maybe\n",
            "type: request\nid: 1\nop: register\nreg: 1\nroles: [subscriber]\ndatastore: main\npath: /a\nschema: [a]\n",
            "type: notify\nreg: 1\nkind: schema\nnodes: []\n",
            "type: notify\nreg: 1\nkind: schema\ndigest: ab\nnodes: 3\n",
            "type: request\nid: -1\nop: call\ndatastore: main\npath: /a\n",
            "type: request\nid: 1\nop: call\ndatastore: main\npath: /a\ntimeout_ms: soon\n",
            "type: request\nop: call\ndatastore: main\npath: /a\n",
            "type: request\nop: cancel\n",
            "type: request\nop: get\ndatastore: main\npath: /a\n",
            "type: request\nid: 1\nop: get\ndatastore: main\n",
            "type: request\nop: list_peers\n",
            "type: request\nid: 1\nop: list_peers\nname: [a]\n",
            "type: request\nop: get_library\n",
            "type: request\nop: get_module\nname: a\n",
            "type: request\nid: 1\nop: get_module\n",
            "type: request\nid: 1\nop: get_module\nname: [a]\n",
            "type: request\nid: 1\nop: get_module\nname: a\nrevision: [b]\n",
            "type: reply\nid: 1\nstatus: fine\n",
            "type: reply\nid: 1\nstatus: error\nerrors: [{code: whoops}]\n",
            "type: reply\nstatus: ok\n",
            "type: reply\nid: 1\nstatus: ok\nstale: /a\n",
            "type: reply\nid: 1\nstatus: ok\nstale: [{a: b}]\n",
            "type: notify\nkind: synced\n",
            "type: notify\nreg: 1\nkind: gone\n",
            "type: notify\nreg: 1\nkind: change\npath: /a\n",
            "type: notify\nreg: 1\nkind: change\ndatastore: main\npath: /a\nedit: erase\n",
        ] {
            assert_eq!(read(t).unwrap_err().code, ErrorCode::BadRequest, "{t}");
        }
    }

    #[test]
    fn a_notice_has_the_number_of_its_registration() {
        let text = |m: Message| String::from_utf8(m.to_bytes().to_vec()).unwrap();
        let synced = text(Message::Notify {
            reg: 5,
            notice: Notice::Synced,
        });
        assert!(
            synced.contains("reg: 5") && !synced.contains("sub"),
            "{synced}"
        );
        let waiting = Message::Notify {
            reg: 5,
            notice: Notice::Owner {
                datastore: "main".into(),
                path: "/a".into(),
                state: OwnerState::Waiting,
            },
        };
        let written = text(waiting.clone());
        assert!(written.contains("state: waiting"), "{written}");
        let limits = Limits::default();
        assert_eq!(Message::from_text(&written, &limits).unwrap(), waiting);
        // the key `sub` and the field `owner` are not there
        for old in [
            "type: notify\nsub: 5\nkind: synced\n",
            "type: notify\nreg: 5\nkind: owner\ndatastore: main\npath: /a\nowner: true\n",
            "type: notify\nreg: 5\nkind: owner\ndatastore: main\npath: /a\nstate: dance\n",
        ] {
            assert!(Message::from_text(old, &limits).is_err(), "{old}");
        }
    }

    #[test]
    fn a_register_survives_writing_and_reading() {
        use crate::ipc::op::{Handle, LostMark, Role};
        let full = Operation::Register {
            reg: 7,
            datastore: "main".into(),
            path: "/system/fan".into(),
            more_paths: Vec::new(),
            roles: vec![Role::Subscriber, Role::Owner],
            handles: vec![Handle::Call, Handle::Check],
            priority: -3,
            on_lost: vec![LostMark::Remove, LostMark::Refuse],
            refresh_ms: Some(500),
            group: Some("ifd".into()),
            initial: false,
            tags: false,
            schema: Some("true".into()),
            loads: false,
            config_only: false,
        };
        let small = Operation::Register {
            reg: 1,
            datastore: "main".into(),
            path: "/a/**".into(),
            more_paths: Vec::new(),
            roles: vec![Role::Subscriber],
            handles: vec![],
            priority: 0,
            on_lost: vec![],
            refresh_ms: None,
            group: None,
            initial: true,
            tags: true,
            schema: None,
            loads: false,
            config_only: false,
        };
        for op in [full, small.clone(), Operation::Unregister { reg: 7 }] {
            let m = request(Some(3), op);
            let text = wire::emit(&m.to_value());
            assert_eq!(read(&text).unwrap(), m, "{text}");
        }
        // only the four fields that a registration needs
        let t = "type: request\nid: 3\nop: register\nreg: 1\ndatastore: main\npath: /a/**\nroles: [subscriber]\n";
        assert_eq!(read(t).unwrap(), request(Some(3), small));
        // `on_lost` is a list on the wire
        let t = "type: request\nid: 3\nop: register\nreg: 1\ndatastore: main\npath: /a\nroles: [owner]\non_lost: [keep]\n";
        assert!(matches!(
            read(t).unwrap(),
            Message::Request { op: Operation::Register { on_lost, .. }, .. } if on_lost == [LostMark::Keep]
        ));
    }

    #[test]
    fn check_and_apply_keep_their_differences() {
        let tagged = |tag: &str, v| Value::Tagged(tag.into(), Box::new(v));
        let entry = |name: &str| Value::Map(vec![("name".into(), Value::scalar(name))]);
        let content = |names: &[&str]| {
            let list = Value::List(names.iter().map(|n| entry(n)).collect());
            Value::Map(vec![
                ("if".into(), tagged("!ydb!list:name", list)),
                ("log".into(), tagged("!ydb!presence", Value::Map(vec![]))),
            ])
        };
        let (reg, timeout_ms) = (1, 4000);
        let datastore = || "running".to_owned();
        let change = |old: Option<Value>, new: Option<Value>, check: bool, back: bool| {
            let datastore = datastore();
            let op = match (&old, &new) {
                (None, _) => DifferenceOp::Created,
                (_, None) => DifferenceOp::Deleted,
                _ => DifferenceOp::Modified,
            };
            // two differences of one registration
            let changes = vec![
                Difference {
                    op,
                    path: "/d:sys".to_owned(),
                    old,
                    new,
                },
                Difference {
                    op: DifferenceOp::Created,
                    path: "/d:ports/port[name=p1]/mtu".to_owned(),
                    old: None,
                    new: Some(Value::scalar("9000")),
                },
            ];
            match check {
                true => Operation::Check {
                    reg,
                    datastore,
                    timeout_ms,
                    changes,
                },
                false => Operation::Apply {
                    reg,
                    datastore,
                    timeout_ms,
                    changes,
                    back,
                },
            }
        };
        let (was, now) = (content(&["e0"]), content(&["e0", "e1"]));
        let ops = [
            change(Some(was.clone()), Some(now.clone()), true, false),
            change(Some(was.clone()), Some(now.clone()), false, false),
            // an `apply` that takes a change back
            change(Some(was.clone()), Some(now.clone()), false, true),
            // a value that is new, and a value that goes
            change(None, Some(now), false, false),
            change(Some(was), None, false, false),
            Operation::Commit {
                datastore: datastore(),
                timeout_ms: Some(9000),
            },
        ];
        for op in ops {
            let m = Message::Request {
                id: Some(7),
                from: Some("hub.1".into()),
                op,
            };
            let text = String::from_utf8(m.to_bytes().to_vec()).unwrap();
            assert_eq!(read_tagged(&text).unwrap(), m, "{text}");
        }
        let text = "type: request\nid: 3\nop: edit\ndatastore: main\ntimeout_ms: 9000\n\
                    edits:\n  - {edit: delete, path: /a}\n";
        let Message::Request { op, .. } = read(text).unwrap() else {
            panic!("no request");
        };
        assert!(
            matches!(
                op,
                Operation::Edit {
                    timeout_ms: Some(9000),
                    ..
                }
            ),
            "{op:?}"
        );
    }

    #[test]
    fn a_register_keeps_one_path_or_a_list_of_paths() {
        let head = "type: request\nid: 3\nop: register\nreg: 1\ndatastore: main\nroles: [owner]\n";
        let paths = |t: &str| match read(&format!("{head}{t}")) {
            Ok(Message::Request {
                op: Operation::Register {
                    path, more_paths, ..
                },
                ..
            }) => Ok((path, more_paths)),
            Ok(other) => panic!("{other:?}"),
            Err(e) => Err(e.code),
        };
        assert_eq!(paths("path: /a\n"), Ok(("/a".into(), vec![])));
        assert_eq!(paths("paths: [/a]\n"), Ok(("/a".into(), vec![])));
        let two = paths("paths: ['/a/l[k=*]/x', /b]\n").unwrap();
        assert_eq!(two, ("/a/l[k=*]/x".into(), vec!["/b".to_owned()]));
        // the list is written as a list, and one path as `path`
        let m = read(&format!("{head}paths: [/a, /b]\n")).unwrap();
        let text = String::from_utf8(m.to_bytes().to_vec()).unwrap();
        assert!(
            text.contains("paths:") && !text.contains("path: "),
            "{text}"
        );
        assert_eq!(read(&text).unwrap(), m);
        let m = read(&format!("{head}paths: [/a]\n")).unwrap();
        let text = String::from_utf8(m.to_bytes().to_vec()).unwrap();
        assert!(
            text.contains("path: /a") && !text.contains("paths"),
            "{text}"
        );
        for bad in [
            "",
            "paths: []\n",
            "paths: /a\n",
            "path: /a\npaths: [/b]\n",
            "paths: [{a: 1}]\n",
        ] {
            assert_eq!(paths(bad), Err(ErrorCode::BadRequest), "{bad}");
        }
    }

    #[test]
    fn a_bad_check_or_apply_is_refused_with_bad_request() {
        let head = "type: request\nid: 3\nop: apply\nreg: 1\ndatastore: main\ntimeout_ms: 9\n";
        for rest in [
            // no entry
            "",
            "changes: []\n",
            "changes: {op: deleted, path: /a, old: 1}\n",
            // the form with one node is not a form of the message
            "path: /a\nold: 1\n",
            // the form with the content of each node is not a form of the message
            "contents:\n  - {path: /a, old: 1}\n",
            // no `op`, and an `op` that does not agree with the values
            "changes:\n  - {path: /a, old: 1}\n",
            "changes:\n  - {op: gone, path: /a, old: 1}\n",
            "changes:\n  - {op: created, path: /a, old: 1}\n",
            "changes:\n  - {op: deleted, path: /a, old: 1, new: 2}\n",
            "changes:\n  - {op: modified, path: /a, new: 2}\n",
            "changes:\n  - {op: modified, path: /a}\n",
            // an entry without a path, and a path that is not one
            "changes:\n  - {op: modified, old: 1, new: 2}\n",
            "changes:\n  - {op: deleted, path: a, old: 1}\n",
            "changes:\n  - {op: deleted, path: '/a/*', old: 1}\n",
            "changes:\n  - {op: deleted, path: /a, old: 1}\n  - {op: deleted, path: /b}\n",
            "back: 1\nchanges:\n  - {op: deleted, path: /a, old: 1}\n",
        ] {
            let t = format!("{head}{rest}");
            assert_eq!(read(&t).unwrap_err().code, ErrorCode::BadRequest, "{t}");
        }
        for t in [
            "type: request\nid: 3\nop: check\ndatastore: main\ntimeout_ms: 9\nchanges:\n  - {op: deleted, path: /a, old: 1}\n",
            "type: request\nid: 3\nop: check\nreg: 1\ndatastore: main\nchanges:\n  - {op: deleted, path: /a, old: 1}\n",
            "type: request\nop: apply\nreg: 1\ndatastore: main\ntimeout_ms: 9\nchanges:\n  - {op: deleted, path: /a, old: 1}\n",
            "type: request\nid: 3\nop: commit\ndatastore: main\ntimeout_ms: soon\n",
        ] {
            assert_eq!(read(t).unwrap_err().code, ErrorCode::BadRequest, "{t}");
        }
        // the same request with a good list is read
        let t = format!("{head}back: true\nchanges:\n  - {{op: deleted, path: /a, old: 1}}\n");
        assert!(matches!(
            read(&t).unwrap(),
            Message::Request {
                op: Operation::Apply { back: true, .. },
                ..
            }
        ));
    }

    #[test]
    fn revert_is_not_an_operation() {
        let t = "type: request\nid: 3\nop: revert\nreg: 1\ndatastore: main\ntimeout_ms: 9\n";
        let Message::Request { op, .. } = read(t).unwrap() else {
            panic!("no request");
        };
        assert_eq!(
            op,
            Operation::Unknown {
                name: "revert".into()
            }
        );
    }

    #[test]
    fn a_bad_register_is_refused_with_bad_request() {
        let head = "type: request\nid: 3\nop: register\nreg: 1\ndatastore: main\npath: /a\n";
        for rest in [
            "",
            "roles: []\n",
            "roles: owner\n",
            "roles: [king]\n",
            "roles: [owner, owner]\n",
            "roles: [owner]\nhandles: [dance]\n",
            "roles: [owner]\nhandles: call\n",
            "roles: [owner]\non_lost: stale\n",
            "roles: [owner]\non_lost: [forget]\n",
            "roles: [owner]\non_lost: [stale, keep]\n",
            "roles: [owner]\npriority: high\n",
            "roles: [owner]\nrefresh_ms: soon\n",
            "roles: [subscriber]\ninitial: maybe\n",
        ] {
            let t = format!("{head}{rest}");
            assert_eq!(read(&t).unwrap_err().code, ErrorCode::BadRequest, "{t}");
        }
        for t in [
            "type: request\nop: register\nreg: 1\ndatastore: main\npath: /a\nroles: [owner]\n",
            "type: request\nid: 3\nop: register\ndatastore: main\npath: /a\nroles: [owner]\n",
            "type: request\nid: 3\nop: unregister\n",
        ] {
            assert_eq!(read(t).unwrap_err().code, ErrorCode::BadRequest, "{t}");
        }
    }

    #[test]
    fn an_unknown_operation_is_read_so_that_it_can_be_answered() {
        let m = read("type: request\nid: 3\nop: dance\n").unwrap();
        assert!(matches!(
            m,
            Message::Request { id: Some(3), op: Operation::Unknown { name }, .. } if name == "dance"
        ));
        assert!(read("type: request\nid: 3\n").is_err());
    }

    #[test]
    fn the_get_of_the_hub_has_a_registration_and_a_list_of_paths() {
        let get = "type: request\nid: 3\nop: get\ndatastore: d\ntimeout_ms: 5\nreg: 1\n";
        assert!(read(get).is_err());
        assert!(read(&format!("{get}paths: /a\n")).is_err());
        let m = read(&format!("{get}paths: [/a, /b]\n")).unwrap();
        assert!(matches!(
            m,
            Message::Request { op: Operation::OwnerGet { reg: 1, paths, initial: false, .. }, .. }
                if paths == ["/a", "/b"]
        ));
        // the operations that `get` replaces
        for old in ["load", "refresh"] {
            let m = read(&format!("type: request\nid: 3\nop: {old}\n")).unwrap();
            let unknown = matches!(
                m,
                Message::Request {
                    op: Operation::Unknown { .. },
                    ..
                }
            );
            assert!(unknown, "{old}");
        }
    }

    #[test]
    fn the_peers_are_listed_with_list_peers_and_not_with_peers() {
        let m = read("type: request\nid: 3\nop: list_peers\nname: fan\n").unwrap();
        assert!(matches!(
            m,
            Message::Request { op: Operation::ListPeers { name: Some(n) }, .. } if n == "fan"
        ));
        let m = read("type: request\nid: 3\nop: peers\n").unwrap();
        assert!(matches!(
            m,
            Message::Request { op: Operation::Unknown { name }, .. } if name == "peers"
        ));
    }

    #[test]
    fn unknown_types_and_session_messages_go_to_the_session_reader() {
        // the message types of the earlier wire form are unknown now
        for t in ["type: dance\n", "type: state\n", "type: response\n"] {
            assert_eq!(read(t).unwrap_err().code, ErrorCode::UnknownType, "{t}");
        }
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
            Code::UnknownOp,
            Code::LockDenied,
            Code::InUse,
            Code::VersionMismatch,
            Code::NoHandler,
        ] {
            assert_eq!(Code::parse(c.as_str()), Some(c));
        }
        assert_eq!(Code::parse("nope"), None);
    }

    #[test]
    fn the_detail_of_an_error_goes_over_the_wire() {
        let detail = ErrorDetail {
            layer: Some(Layer::Schema),
            error_tag: Some("operation-failed".into()),
            error_app_tag: Some("data-not-unique".into()),
            error_path: Some("/ports/port[name=b]".into()),
            error_info: vec![("non-unique".into(), "/ports/port[name=b]/a".into())],
        };
        let m = Message::Reply {
            to: None,
            reply: Reply {
                version: None,
                id: 3,
                result: Err((Code::Invalid, "no".into())),
                stale: Vec::new(),
                detail: Some(Box::new(detail)),
                unrefreshed: Vec::new(),
                warnings: Vec::new(),
                metadata: None,
            },
        };
        let back = Message::from_text(
            std::str::from_utf8(&m.to_bytes()).unwrap(),
            &Default::default(),
        );
        assert_eq!(back.map_err(|e| e.message), Ok(m));
        for bad in ["error_info: x", "error_info: [{name: a}]", "error_tag: [a]"] {
            let text =
                format!("type: reply\nid: 3\nstatus: error\nerrors: [{{code: invalid, {bad}}}]\n");
            assert!(
                Message::from_text(&text, &Default::default()).is_err(),
                "{bad}"
            );
        }
    }

    /// The fields of the message `m`, as the wire has them.
    fn fields(m: &Message) -> Value {
        let text = String::from_utf8(m.to_bytes().to_vec()).unwrap();
        wire::parse(&text, &Limits::default().with_owner_tags()).unwrap()
    }

    const ENTRY: &str = "{code: invalid, layer: schema, error_tag: operation-failed, \
                         error_path: /ports/limit, message: no}";

    #[test]
    fn an_error_reply_has_its_errors_in_a_list() {
        let text = format!("type: reply\nid: 3\nstatus: error\nerrors: [{ENTRY}]\n");
        let m = read(&text).unwrap();
        let Message::Reply { reply, .. } = &m else {
            panic!("{m:?}")
        };
        assert_eq!(reply.result, Err((Code::Invalid, "no".into())));
        let detail = reply.detail.as_ref().unwrap();
        assert_eq!(detail.error_path.as_deref(), Some("/ports/limit"));
        // the fields of the error are in the entry, not beside `id`
        let wire = fields(&m);
        let entries = wire.get("errors").and_then(Value::as_list).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].get("code"), Some(&Value::scalar("invalid")));
        assert_eq!(entries[0].get("message"), Some(&Value::scalar("no")));
        assert_eq!(wire.get("code"), None);
        assert_eq!(wire.get("message"), None);
        assert_eq!(wire.get("layer"), None);
    }

    #[test]
    fn a_reply_with_ok_has_its_warnings_in_a_list() {
        let text = format!(
            "type: reply\nid: 3\nstatus: ok\nwarnings: [{ENTRY}, {{code: in_use, message: later}}]\n"
        );
        let m = read(&text).unwrap();
        let Message::Reply { reply, .. } = &m else {
            panic!("{m:?}")
        };
        assert_eq!(reply.result, Ok(None));
        assert_eq!(reply.warnings.len(), 2);
        assert_eq!(reply.warnings[0].code, Code::Invalid);
        let detail = reply.warnings[0].detail.as_ref().unwrap();
        assert_eq!(detail.error_path.as_deref(), Some("/ports/limit"));
        assert_eq!(reply.warnings[1].code, Code::InUse);
        assert_eq!(reply.warnings[1].message, "later");
        let wire = fields(&m);
        let entries = wire.get("warnings").and_then(Value::as_list).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].get("code"), Some(&Value::scalar("in_use")));
        // without a warning, the key is absent
        let m = read("type: reply\nid: 3\nstatus: ok\n").unwrap();
        assert_eq!(fields(&m).get("warnings"), None);
    }

    #[test]
    fn a_reply_with_warnings_in_a_wrong_form_or_with_an_error_is_refused() {
        for bad in [
            "status: ok\nwarnings: text",
            "status: ok\nwarnings: [text]",
            "status: ok\nwarnings: [{message: no}]",
            "status: error\nerrors: [{code: invalid}]\nwarnings: [{code: in_use}]",
        ] {
            let text = format!("type: reply\nid: 3\n{bad}\n");
            assert!(read(&text).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_error_reply_without_a_correct_list_of_errors_is_refused() {
        for bad in [
            "code: invalid\nmessage: no",
            "errors: []",
            "errors: {code: invalid}",
            "errors: [text]",
            "errors: [{message: no}]",
            "errors: [{code: whoops}]",
            "errors: [{code: invalid, error_info: x}]",
            "errors: [{code: invalid, error_tag: [a]}]",
        ] {
            let text = format!("type: reply\nid: 3\nstatus: error\n{bad}\n");
            assert!(read(&text).is_err(), "{bad}");
        }
        // a reply without an error has no errors
        let text = format!("type: reply\nid: 3\nstatus: ok\nerrors: [{ENTRY}]\n");
        assert!(read(&text).is_err());
    }

    #[test]
    fn the_notice_of_a_load_has_errors_and_warnings_with_the_fields_of_an_error() {
        let text = format!(
            "type: notify\nreg: 7\nkind: loaded\ndatastore: running\n\
             errors: [{ENTRY}]\nwarnings: [{ENTRY}, {{code: in_use, message: later}}]\n"
        );
        let m = read(&text).unwrap();
        let wire = fields(&m);
        for (key, count) in [("errors", 1), ("warnings", 2)] {
            let entries = wire.get(key).and_then(Value::as_list).unwrap();
            assert_eq!(entries.len(), count, "{key}");
            let path = Value::scalar("/ports/limit");
            assert_eq!(entries[0].get("error_path"), Some(&path), "{key}");
        }
        assert_eq!(wire.get("code"), None);
        assert_eq!(
            read(std::str::from_utf8(&m.to_bytes()).unwrap()).ok(),
            Some(m)
        );
    }

    #[test]
    fn a_notice_of_a_load_with_a_text_as_a_warning_is_refused() {
        let head = "type: notify\nreg: 7\nkind: loaded\ndatastore: running\n";
        for bad in [
            "warnings: [text]",
            "warnings: {code: invalid}",
            "errors: [text]",
            "errors: []",
            "code: invalid\nmessage: no",
        ] {
            assert!(read(&format!("{head}{bad}\n")).is_err(), "{bad}");
        }
        assert!(read(head).is_ok());
    }
}
