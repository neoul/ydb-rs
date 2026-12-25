//! The operation layer (docs/ipc-design.md, "Operations"): what a `request` asks for,
//! as the field `op` and its parameters.

use super::hub::path::parse_path;
use super::wire::Value;

/// What the hub does with the data of a lost owner (docs/ipc-design.md,
/// "Liveliness").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum OnLost {
    /// The hub removes the data.
    Remove,
    /// The data stays, and the hub marks it as stale.
    #[default]
    Stale,
    /// The data stays as it is.
    Keep,
}

impl std::str::FromStr for OnLost {
    type Err = crate::Error;

    /// `remove`, `stale` or `keep`.
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name {
            "remove" => Ok(OnLost::Remove),
            "stale" => Ok(OnLost::Stale),
            "keep" => Ok(OnLost::Keep),
            o => Err(crate::Error::InvalidValue(format!(
                "on_lost is remove, stale or keep, not `{o}`"
            ))),
        }
    }
}

/// The state of an owner at its path (docs/register-design.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnerState {
    /// The owner is active, and it has the highest priority of the path.
    First,
    /// Another owner has the path. This one waits.
    Waiting,
}

impl OwnerState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            OwnerState::First => "first",
            OwnerState::Waiting => "waiting",
        }
    }
}

/// The scope of the reply to an `edit` (docs/ipc-design.md, "Acknowledgement scope").
/// What a peer does at the path of a registration (docs/register-design.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    Subscriber,
    Owner,
}

/// A request that an owner answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Handle {
    Call,
    Check,
}

/// One mark of `on_lost`: what the hub does when the owner is lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LostMark {
    Remove,
    Stale,
    Keep,
    Refuse,
}

const ROLES: [(&str, Role); 2] = [("subscriber", Role::Subscriber), ("owner", Role::Owner)];
const HANDLES: [(&str, Handle); 2] = [("call", Handle::Call), ("check", Handle::Check)];
const LOST_MARKS: [(&str, LostMark); 4] = [
    ("remove", LostMark::Remove),
    ("stale", LostMark::Stale),
    ("keep", LostMark::Keep),
    ("refuse", LostMark::Refuse),
];

/// The list of names at `k`, each one time. Without the field, the list is empty.
fn names<T: Copy + PartialEq>(v: &Value, k: &str, known: &[(&str, T)]) -> Result<Vec<T>, String> {
    let Some(list) = v.get(k) else {
        return Ok(Vec::new());
    };
    let list = list
        .as_list()
        .ok_or_else(|| format!("`{k}` must be a list"))?;
    let mut out = Vec::new();
    for item in list {
        let name = item.as_str().unwrap_or_default();
        let found = known.iter().find(|(n, _)| *n == name);
        let (_, value) = found.ok_or_else(|| format!("`{k}` has the unknown entry `{name}`"))?;
        if out.contains(value) {
            return Err(format!("`{k}` has `{name}` two times"));
        }
        out.push(*value);
    }
    Ok(out)
}

fn write_names<T: PartialEq>(
    m: &mut Vec<(String, Value)>,
    k: &str,
    known: &[(&str, T)],
    list: &[T],
) {
    let name = |x: &T| {
        known
            .iter()
            .find(|(_, v)| v == x)
            .map(|(n, _)| Value::scalar(*n))
    };
    m.push((
        k.into(),
        Value::List(list.iter().filter_map(name).collect()),
    ));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum Ack {
    /// The hub applied the edit.
    #[default]
    Back2Back,
    /// The hub applied it and queued it to every matching subscriber.
    End2End,
}

/// What one entry of an `edit` does (the operations of `Yangdb::apply`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditKind {
    /// Merge the payload at the path.
    Merge,
    /// Delete the node at the path, then write the payload there.
    Replace,
    /// Like `Merge`, but there must be no node at the path.
    Create,
    /// Delete the node at the path, which must exist.
    Delete,
    /// Delete the node at the path if it exists.
    Remove,
    /// Change nothing. The node at the path must exist (RFC 6241 §7.2).
    None,
}

impl EditKind {
    const ALL: [EditKind; 6] = [
        EditKind::Merge,
        EditKind::Replace,
        EditKind::Create,
        EditKind::Delete,
        EditKind::Remove,
        EditKind::None,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            EditKind::Merge => "merge",
            EditKind::Replace => "replace",
            EditKind::Create => "create",
            EditKind::Delete => "delete",
            EditKind::Remove => "remove",
            EditKind::None => "none",
        }
    }

    /// Whether the entry carries a value.
    pub(crate) fn has_payload(self) -> bool {
        matches!(self, EditKind::Merge | EditKind::Replace | EditKind::Create)
    }
}

/// One entry of an `edit`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Change {
    pub kind: EditKind,
    pub path: String,
    pub payload: Option<Value>,
}

/// The kind of the nodes that a `get` gives (docs/write-rule-design.md).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Nodes {
    /// Each node.
    #[default]
    All,
    /// The `config true` nodes of the schema.
    Config,
    /// The `config false` nodes of the schema, and the keys of their list entries.
    State,
}

/// The operation of a `request`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    /// Read the content at a path once.
    Get {
        datastore: String,
        path: String,
        /// How long the hub waits for the owners that it asks for fresh data
        /// (docs/pull-read-design.md).
        timeout_ms: Option<u64>,
        /// The kind of the nodes of the answer.
        content: Nodes,
        /// The answer tells the time and the owners of the nodes
        /// (docs/node-metadata-design.md).
        metadata: bool,
    },
    /// Ask the hub for the peers (all, or those called `name`).
    ListPeers { name: Option<String> },
    /// Ask the hub for its YANG library (docs/yang-library-design.md).
    GetLibrary,
    /// Ask the hub for the text of a module or a submodule (docs/yang-library-design.md).
    GetModule {
        name: String,
        revision: Option<String>,
    },
    /// Tell the hub what the peer does at a path (docs/register-design.md).
    Register {
        /// Chosen by the peer, unique on its connection.
        reg: u64,
        datastore: String,
        path: String,
        /// The paths after the first one, for an owner that names more than one
        /// (docs/register-design.md).
        more_paths: Vec<String>,
        roles: Vec<Role>,
        /// The requests that the owner answers.
        handles: Vec<Handle>,
        priority: i64,
        on_lost: Vec<LostMark>,
        refresh_ms: Option<u64>,
        /// The peers with the same group are copies of one program
        /// (docs/write-rule-design.md).
        group: Option<String>,
        /// Send the current content first.
        initial: bool,
        /// Send the tags of the lists in each payload (docs/local-data-design.md).
        tags: bool,
        /// Send the subset of the schema before the content (docs/peer-schema-design.md).
        schema: Option<String>,
        /// Tell the subscriber the loads of the owners and the end of the start
        /// (docs/storage-peer-design.md).
        loads: bool,
        /// The subscriber gets the configuration, and no state (`content: config`).
        config_only: bool,
    },
    /// End the registration `reg`.
    Unregister { reg: u64 },
    /// Change the content: all entries apply, or none.
    Edit {
        datastore: String,
        edits: Vec<Change>,
        ack: Ack,
        /// An edit by a peer that does not own the path is dropped, not refused.
        ignore: bool,
        /// Refuse the edit if the datastore does not have this version.
        if_version: Option<String>,
        /// Judge each entry against the datastore before the edit (RFC 6241 §7.2).
        before: bool,
        /// How long the hub waits for the owners that examine and apply the change
        /// (docs/transaction-design.md).
        timeout_ms: Option<u64>,
    },
    /// Tell the subscribers that something happened; the hub does not store it.
    Event {
        datastore: String,
        path: String,
        payload: Option<Value>,
    },
    /// Ask the owner of a path to do something. `reg` is the registration of the owner. The
    /// hub writes it in the message to the owner.
    Call {
        reg: Option<u64>,
        datastore: String,
        path: String,
        timeout_ms: Option<u64>,
        payload: Option<Value>,
    },
    /// The `get` of the hub: it asks the owner registration `reg` for its data of now at
    /// `paths`. The payload of the reply is one tree from the root. Only the hub sends it
    /// (docs/owner-load-design.md).
    OwnerGet {
        reg: u64,
        datastore: String,
        paths: Vec<String>,
        timeout_ms: u64,
        /// The first request of the registration. Without it, a peer reads
        /// (docs/pull-read-design.md).
        initial: bool,
    },
    /// Give up the call with the id `target`.
    Cancel { target: u64 },
    /// Keep the other peers from changing a datastore (RFC 6241 §7.5).
    Lock { datastore: String },
    /// Give up the lock (RFC 6241 §7.6).
    Unlock { datastore: String },
    /// Give the datastore of `commit_to` the content of the candidate (RFC 6241 §8.3.4.1).
    Commit {
        datastore: String,
        /// As `timeout_ms` of an `edit`.
        timeout_ms: Option<u64>,
    },
    /// The hub asks an owner to examine a change: the differences of the nodes that the
    /// paths of the registration `reg` match. The owner changes nothing
    /// (docs/transaction-design.md). Only the hub sends it.
    Check {
        reg: u64,
        datastore: String,
        timeout_ms: u64,
        changes: Vec<Difference>,
    },
    /// The hub asks an owner to apply a change. To take a change back, the hub sends the
    /// differences the other way, with `back`.
    Apply {
        reg: u64,
        datastore: String,
        timeout_ms: u64,
        changes: Vec<Difference>,
        /// The request takes back a change that the owner applied.
        back: bool,
    },
    /// Give the candidate the content of its `commit_to` again (§8.3.4.2).
    Discard { datastore: String },
    /// Check all of a datastore against its schema (§8.6.4.1).
    Validate { datastore: String },
    /// An operation that this version does not know.
    Unknown { name: String },
}

fn text(v: &Value, k: &str) -> Result<String, String> {
    v.get(k)
        .ok_or_else(|| format!("`{k}` is missing"))?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("`{k}` must be a string"))
}

pub(super) fn opt_text(v: &Value, k: &str) -> Result<Option<String>, String> {
    match v.get(k) {
        None => Ok(None),
        Some(_) => text(v, k).map(Some),
    }
}

pub(super) fn num(v: &Value, k: &str) -> Result<u64, String> {
    let t = text(v, k)?;
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("`{k}` must be a number"));
    }
    t.parse().map_err(|_| format!("`{k}` is too large"))
}

pub(super) fn opt_num(v: &Value, k: &str) -> Result<Option<u64>, String> {
    match v.get(k) {
        None => Ok(None),
        Some(_) => num(v, k).map(Some),
    }
}

fn signed(v: &Value, k: &str) -> Result<Option<i64>, String> {
    match opt_text(v, k)? {
        None => Ok(None),
        Some(t) => t
            .parse()
            .map(Some)
            .map_err(|_| format!("`{k}` must be a number")),
    }
}

pub(super) fn flag(v: &Value, k: &str) -> Result<Option<bool>, String> {
    match v.get(k).map(|x| x.as_str()) {
        None => Ok(None),
        Some(Some("true")) => Ok(Some(true)),
        Some(Some("false")) => Ok(Some(false)),
        _ => Err(format!("`{k}` must be true or false")),
    }
}

fn change_from(v: &Value) -> Result<Change, String> {
    let edit = text(v, "edit")?;
    let kind = EditKind::ALL
        .into_iter()
        .find(|k| k.as_str() == edit)
        .ok_or_else(|| {
            format!("`edit` is merge, replace, create, delete, remove or none, not `{edit}`")
        })?;
    Ok(Change {
        kind,
        path: text(v, "path")?,
        payload: v.get("payload").cloned(),
    })
}

/// What happens to the node of a [`Difference`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DifferenceOp {
    Created,
    Modified,
    Deleted,
}

impl DifferenceOp {
    pub fn as_str(self) -> &'static str {
        match self {
            DifferenceOp::Created => "created",
            DifferenceOp::Modified => "modified",
            DifferenceOp::Deleted => "deleted",
        }
    }
}

/// One difference of a `check` or of an `apply`: a leaf, a value of a leaf-list, an entry
/// of a list or a container with presence, with its value before and after the change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Difference {
    pub op: DifferenceOp,
    pub path: String,
    /// The value before. `None` for [`DifferenceOp::Created`].
    pub old: Option<Value>,
    /// The value after. `None` for [`DifferenceOp::Deleted`].
    pub new: Option<Value>,
}

impl Difference {
    /// The difference that takes this one back.
    pub fn back(&self) -> Difference {
        Difference {
            op: match self.op {
                DifferenceOp::Created => DifferenceOp::Deleted,
                DifferenceOp::Modified => DifferenceOp::Modified,
                DifferenceOp::Deleted => DifferenceOp::Created,
            },
            path: self.path.clone(),
            old: self.new.clone(),
            new: self.old.clone(),
        }
    }
}

/// The differences of a `check` or an `apply`: one at the least. An entry has `old` if its
/// node was there, and `new` if its node is there.
fn changes_from(v: &Value) -> Result<Vec<Difference>, String> {
    let Some(Value::List(list)) = v.get("changes") else {
        return Err("`changes` must be a list".into());
    };
    if list.is_empty() {
        return Err("`changes` needs one entry or more".into());
    }
    let one = |e: &Value| {
        let path = text(e, "path")?;
        parse_path(&path)?;
        let (old, new) = (e.get("old").cloned(), e.get("new").cloned());
        let op = match (text(e, "op")?.as_str(), &old, &new) {
            ("created", None, Some(_)) => DifferenceOp::Created,
            ("modified", Some(_), Some(_)) => DifferenceOp::Modified,
            ("deleted", Some(_), None) => DifferenceOp::Deleted,
            (op, ..) => return Err(format!("`{op}` does not agree with `old` and `new`")),
        };
        Ok(Difference { op, path, old, new })
    };
    list.iter().map(one).collect()
}

/// The paths of a `register`: `path`, or the list `paths` with one path or more.
fn paths_from(v: &Value) -> Result<(String, Vec<String>), String> {
    let Some(list) = v.get("paths") else {
        return Ok((text(v, "path")?, Vec::new()));
    };
    if v.get("path").is_some() {
        return Err("`path` and `paths` are not for one request".into());
    }
    let Value::List(list) = list else {
        return Err("`paths` must be a list".into());
    };
    let one = |p: &Value| {
        p.as_str()
            .map(str::to_owned)
            .ok_or("a path of `paths` must be a text")
    };
    let mut all = list
        .iter()
        .map(one)
        .collect::<Result<Vec<_>, _>>()?
        .into_iter();
    let first = all.next().ok_or("`paths` needs one path or more")?;
    Ok((first, all.collect()))
}

pub(super) fn s(k: &str, v: impl ToString) -> (String, Value) {
    (k.to_string(), Value::scalar(v.to_string()))
}

impl Operation {
    /// The value of the field `op`.
    pub(crate) fn name(&self) -> &str {
        match self {
            Operation::Get { .. } => "get",
            Operation::ListPeers { .. } => "list_peers",
            Operation::GetLibrary => "get_library",
            Operation::GetModule { .. } => "get_module",
            Operation::Register { .. } => "register",
            Operation::Unregister { .. } => "unregister",
            Operation::Edit { .. } => "edit",
            Operation::Event { .. } => "event",
            Operation::Call { .. } => "call",
            Operation::OwnerGet { .. } => "get",
            Operation::Cancel { .. } => "cancel",
            Operation::Lock { .. } => "lock",
            Operation::Unlock { .. } => "unlock",
            Operation::Commit { .. } => "commit",
            Operation::Check { .. } => "check",
            Operation::Apply { .. } => "apply",
            Operation::Discard { .. } => "discard",
            Operation::Validate { .. } => "validate",
            Operation::Unknown { name } => name,
        }
    }

    /// Whether the request must have an `id`, because its reply is the result.
    fn needs_id(&self) -> bool {
        matches!(
            self,
            Operation::Get { .. }
                | Operation::Register { .. }
                | Operation::ListPeers { .. }
                | Operation::GetLibrary
                | Operation::GetModule { .. }
                | Operation::Call { .. }
                | Operation::OwnerGet { .. }
                | Operation::Lock { .. }
                | Operation::Unlock { .. }
                | Operation::Commit { .. }
                | Operation::Check { .. }
                | Operation::Apply { .. }
                | Operation::Discard { .. }
                | Operation::Validate { .. }
        )
    }

    /// Read the field `op` and the parameters of the request `v`.
    pub(super) fn read(v: &Value, id: Option<u64>) -> Result<Operation, String> {
        let name = text(v, "op")?;
        let datastore = || text(v, "datastore");
        let path = || text(v, "path");
        let payload = || v.get("payload").cloned();
        let op = match name.as_str() {
            // the fields of the `get` of the hub to an owner
            "get"
                if ["reg", "paths", "initial"]
                    .iter()
                    .any(|k| v.get(k).is_some()) =>
            {
                let (path, more) = paths_from(v)?;
                Operation::OwnerGet {
                    reg: num(v, "reg")?,
                    datastore: datastore()?,
                    paths: std::iter::once(path).chain(more).collect(),
                    timeout_ms: num(v, "timeout_ms")?,
                    initial: flag(v, "initial")?.unwrap_or(false),
                }
            }
            "get" => Operation::Get {
                datastore: datastore()?,
                path: path()?,
                timeout_ms: opt_num(v, "timeout_ms")?,
                content: match opt_text(v, "content")?.as_deref() {
                    None | Some("all") => Nodes::All,
                    Some("config") => Nodes::Config,
                    Some("state") => Nodes::State,
                    Some(o) => return Err(format!("`content` is all, config or state, not `{o}`")),
                },
                metadata: flag(v, "metadata")?.unwrap_or(false),
            },
            "register" => {
                let roles = names(v, "roles", &ROLES)?;
                if roles.is_empty() {
                    return Err("`roles` needs one role or more".into());
                }
                let on_lost = names(v, "on_lost", &LOST_MARKS)?;
                if on_lost.iter().filter(|m| **m != LostMark::Refuse).count() > 1 {
                    return Err("`on_lost` has one of remove, stale and keep".into());
                }
                let (path, more_paths) = paths_from(v)?;
                Operation::Register {
                    reg: num(v, "reg")?,
                    datastore: datastore()?,
                    path,
                    more_paths,
                    roles,
                    handles: names(v, "handles", &HANDLES)?,
                    priority: signed(v, "priority")?.unwrap_or(0),
                    on_lost,
                    refresh_ms: opt_num(v, "refresh_ms")?,
                    group: opt_text(v, "group")?,
                    initial: flag(v, "initial")?.unwrap_or(true),
                    tags: flag(v, "tags")?.unwrap_or(true),
                    schema: opt_text(v, "schema")?,
                    loads: flag(v, "loads")?.unwrap_or(false),
                    config_only: match opt_text(v, "content")?.as_deref() {
                        None | Some("all") => false,
                        Some("config") => true,
                        Some(o) => return Err(format!("`content` is all or config, not `{o}`")),
                    },
                }
            }
            "unregister" => Operation::Unregister {
                reg: num(v, "reg")?,
            },
            "list_peers" => Operation::ListPeers {
                name: opt_text(v, "name")?,
            },
            "get_library" => Operation::GetLibrary,
            "get_module" => Operation::GetModule {
                name: text(v, "name")?,
                revision: opt_text(v, "revision")?,
            },
            "edit" => Operation::Edit {
                timeout_ms: opt_num(v, "timeout_ms")?,
                before: flag(v, "before")?.unwrap_or(false),
                datastore: datastore()?,
                if_version: opt_text(v, "if_version")?,
                edits: v
                    .get("edits")
                    .and_then(Value::as_list)
                    .ok_or("`edits` must be a list")?
                    .iter()
                    .map(change_from)
                    .collect::<Result<_, _>>()?,
                ack: match opt_text(v, "ack")?.as_deref() {
                    None | Some("back2back") => Ack::Back2Back,
                    Some("end2end") => Ack::End2End,
                    Some(o) => return Err(format!("`ack` is back2back or end2end, not `{o}`")),
                },
                ignore: match opt_text(v, "on_not_owner")?.as_deref() {
                    None | Some("reject") => false,
                    Some("ignore") => true,
                    Some(o) => {
                        return Err(format!("`on_not_owner` is reject or ignore, not `{o}`"))
                    }
                },
            },
            "event" => Operation::Event {
                datastore: datastore()?,
                path: path()?,
                payload: payload(),
            },
            "call" => Operation::Call {
                reg: opt_num(v, "reg")?,
                datastore: datastore()?,
                path: path()?,
                timeout_ms: opt_num(v, "timeout_ms")?,
                payload: payload(),
            },
            "cancel" => Operation::Cancel {
                target: num(v, "target")?,
            },
            "lock" => Operation::Lock {
                datastore: datastore()?,
            },
            "unlock" => Operation::Unlock {
                datastore: datastore()?,
            },
            "commit" => Operation::Commit {
                datastore: datastore()?,
                timeout_ms: opt_num(v, "timeout_ms")?,
            },
            "check" => Operation::Check {
                reg: num(v, "reg")?,
                datastore: datastore()?,
                timeout_ms: num(v, "timeout_ms")?,
                changes: changes_from(v)?,
            },
            "apply" => Operation::Apply {
                reg: num(v, "reg")?,
                datastore: datastore()?,
                timeout_ms: num(v, "timeout_ms")?,
                changes: changes_from(v)?,
                back: flag(v, "back")?.unwrap_or(false),
            },
            "discard" => Operation::Discard {
                datastore: datastore()?,
            },
            "validate" => Operation::Validate {
                datastore: datastore()?,
            },
            _ => Operation::Unknown { name },
        };
        if op.needs_id() && id.is_none() {
            return Err(format!("`{}` needs an `id`", op.name()));
        }
        Ok(op)
    }

    /// Append the parameters (not `op`) to the fields of a request.
    pub(super) fn write(&self, m: &mut Vec<(String, Value)>) {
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
            Operation::Get {
                datastore,
                path,
                timeout_ms,
                content,
                metadata,
            } => {
                at(m, datastore, path);
                if let Some(t) = timeout_ms {
                    m.push(s("timeout_ms", t));
                }
                match content {
                    Nodes::All => {}
                    Nodes::Config => m.push(s("content", "config")),
                    Nodes::State => m.push(s("content", "state")),
                }
                if *metadata {
                    m.push(s("metadata", true));
                }
            }
            Operation::OwnerGet {
                reg,
                datastore,
                paths,
                timeout_ms,
                initial,
            } => {
                m.push(s("reg", reg));
                m.push(s("datastore", datastore));
                let paths = paths.iter().map(Value::scalar).collect();
                m.push(("paths".into(), Value::List(paths)));
                m.push(s("timeout_ms", timeout_ms));
                if *initial {
                    m.push(s("initial", true));
                }
            }
            Operation::Unregister { reg } => m.push(s("reg", reg)),
            Operation::Register {
                reg,
                datastore,
                path,
                more_paths,
                roles,
                handles,
                priority,
                on_lost,
                refresh_ms,
                group,
                initial,
                tags,
                schema,
                loads,
                config_only,
            } => {
                m.push(s("reg", reg));
                if more_paths.is_empty() {
                    at(m, datastore, path);
                } else {
                    m.push(s("datastore", datastore));
                    let all = std::iter::once(path).chain(more_paths);
                    let all = all.map(|p| Value::scalar(p.as_str())).collect();
                    m.push(("paths".into(), Value::List(all)));
                }
                write_names(m, "roles", &ROLES, roles);
                // the defaults are not written
                if !handles.is_empty() {
                    write_names(m, "handles", &HANDLES, handles);
                }
                if *priority != 0 {
                    m.push(s("priority", priority));
                }
                if !on_lost.is_empty() {
                    write_names(m, "on_lost", &LOST_MARKS, on_lost);
                }
                if let Some(r) = refresh_ms {
                    m.push(s("refresh_ms", r));
                }
                if let Some(group) = group {
                    m.push(s("group", group));
                }
                if let Some(schema) = schema {
                    m.push(s("schema", schema));
                }
                if !initial {
                    m.push(s("initial", "false"));
                }
                if !tags {
                    m.push(s("tags", "false"));
                }
                if *loads {
                    m.push(s("loads", "true"));
                }
                if *config_only {
                    m.push(s("content", "config"));
                }
            }
            Operation::ListPeers { name } => {
                if let Some(n) = name {
                    m.push(s("name", n));
                }
            }
            Operation::GetLibrary => {}
            Operation::GetModule { name, revision } => {
                m.push(s("name", name));
                if let Some(r) = revision {
                    m.push(s("revision", r));
                }
            }
            Operation::Edit {
                datastore,
                edits,
                ack,
                ignore,
                if_version,
                before,
                timeout_ms,
            } => {
                m.push(s("datastore", datastore));
                if let Some(t) = timeout_ms {
                    m.push(s("timeout_ms", t));
                }
                if *before {
                    m.push(s("before", "true"));
                }
                if let Some(v) = if_version {
                    m.push(s("if_version", v));
                }
                if *ack == Ack::End2End {
                    m.push(s("ack", "end2end"));
                }
                if *ignore {
                    m.push(s("on_not_owner", "ignore"));
                }
                let list = edits
                    .iter()
                    .map(|c| {
                        let mut e = vec![s("edit", c.kind.as_str()), s("path", &c.path)];
                        body(&mut e, &c.payload);
                        Value::Map(e)
                    })
                    .collect();
                m.push(("edits".into(), Value::List(list)));
            }
            Operation::Event {
                datastore,
                path,
                payload,
            } => {
                at(m, datastore, path);
                body(m, payload);
            }
            Operation::Call {
                reg,
                datastore,
                path,
                timeout_ms,
                payload,
            } => {
                if let Some(reg) = reg {
                    m.push(s("reg", reg));
                }
                at(m, datastore, path);
                if let Some(t) = timeout_ms {
                    m.push(s("timeout_ms", t));
                }
                body(m, payload);
            }
            Operation::Commit {
                datastore,
                timeout_ms,
            } => {
                m.push(s("datastore", datastore));
                if let Some(t) = timeout_ms {
                    m.push(s("timeout_ms", t));
                }
            }
            Operation::Check {
                reg,
                datastore,
                timeout_ms,
                changes,
            }
            | Operation::Apply {
                reg,
                datastore,
                timeout_ms,
                changes,
                ..
            } => {
                m.push(s("reg", reg));
                m.push(s("datastore", datastore));
                m.push(s("timeout_ms", timeout_ms));
                if matches!(self, Operation::Apply { back: true, .. }) {
                    m.push(s("back", "true"));
                }
                let one = |c: &Difference| {
                    let mut e = vec![s("op", c.op.as_str()), s("path", &c.path)];
                    e.extend(c.old.clone().map(|v| ("old".to_owned(), v)));
                    e.extend(c.new.clone().map(|v| ("new".to_owned(), v)));
                    Value::Map(e)
                };
                m.push((
                    "changes".into(),
                    Value::List(changes.iter().map(one).collect()),
                ));
            }
            Operation::Lock { datastore }
            | Operation::Unlock { datastore }
            | Operation::Discard { datastore }
            | Operation::Validate { datastore } => {
                m.push(s("datastore", datastore));
            }
            Operation::Cancel { target } => m.push(s("target", target)),
            Operation::Unknown { .. } => {}
        }
    }
}
