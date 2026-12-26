//! Reading: `get`, subscriptions and the notifications to subscribers.

use super::*;
use crate::ipc::message::{Cause, Fault};
use crate::node::Node;
use crate::schema::SchemaSet;

/// The stale marks of `datastore` that touch `path`.
fn s_marks(
    stores: &HashMap<String, Box<dyn Backend>>,
    datastore: &str,
    path: &[String],
) -> Vec<Vec<String>> {
    stores
        .get(datastore)
        .map(|s| s.stale_marks(path))
        .unwrap_or_default()
}

/// What the answer to a `get` has.
#[derive(Clone, Copy)]
pub(super) struct Wanted {
    /// The kind of the nodes.
    pub nodes: Nodes,
    /// The time and the owners of the nodes too (docs/node-metadata-design.md).
    pub metadata: bool,
}

/// The options of a `subscribe`.
pub(super) struct SubOptions {
    pub initial: bool,
    pub tags: bool,
    /// `true`, or the digest of the subset that the peer has.
    pub schema: Option<String>,
}

/// The digest of the text of a subset: FNV-1a, 64 bits, as 16 hexadecimal digits. Each build
/// gives the same digest for the same text.
pub(crate) fn digest_of(text: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The names to the deepest node of a subset, by the children.
fn deepest(nodes: &Node) -> Vec<String> {
    let mut best = Vec::new();
    for (_, node) in nodes.children() {
        let mut path = vec![node
            .get("name")
            .and_then(Node::as_str)
            .unwrap_or("?")
            .to_owned()];
        if let Some(children) = node.get("children") {
            path.extend(deepest(children));
        }
        if path.len() > best.len() {
            best = path;
        }
    }
    best
}

/// Refuse a schema whose subset nests deeper than the reader of a peer takes. A peer that
/// cannot read one message loses its connection, so the hub does not start with such a
/// schema (docs/peer-schema-design.md).
pub(super) fn subset_fits(datastore: &str, schema: &SchemaSet) -> Result<(), String> {
    let Ok(subset) = schema.subset("/**") else {
        return Ok(());
    };
    let Some(nodes) = subset.get("nodes") else {
        return Ok(());
    };
    let notice = Notice::Schema {
        digest: String::new(),
        nodes: Some(config::value_of(nodes)),
        more: false,
    };
    let depth = Message::Notify { reg: 0, notice }.to_value().depth();
    let limit = crate::ipc::wire::Limits::default().depth;
    if depth <= limit {
        return Ok(());
    }
    Err(format!(
        "datastore `{datastore}`: the schema nests too deep at `/{}`: its subset for a peer \
         has {depth} levels, and a message has {limit} at the most",
        deepest(nodes).join("/")
    ))
}

impl Hub {
    pub(super) fn notify_stale(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        path: &[String],
        now: Instant,
    ) {
        let targets: Vec<(u64, u64)> = self
            .subs
            .matching(datastore, path)
            .map(|s| (s.conn, s.id))
            .collect();
        let shown = self.shown(datastore, path);
        for (conn, sub) in targets {
            let notice = Notice::Stale {
                datastore: datastore.to_owned(),
                path: shown.clone(),
            };
            let m = Message::Notify { reg: sub, notice };
            self.send(out, conn, &m, now);
        }
    }

    /// Tell every subscriber what the edit `done` changed.
    pub(super) fn notify(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        done: Vec<store::Done>,
        now: Instant,
    ) {
        let mut all = Vec::new();
        self.changes(&mut all, datastore, &done, false);
        if self.subs.of_config(datastore) {
            let done = config::without_positions(done);
            self.changes(&mut all, datastore, &done, true);
        }
        // A subscriber with `loads` takes one edit as one change
        // (docs/storage-peer-design.md).
        let mut ends = HashSet::new();
        for c in all.iter_mut().rev() {
            c.more = c.loads && !ends.insert((c.conn, c.sub));
        }
        for c in all {
            self.send_change(out, datastore, c, now);
        }
    }

    /// Add the changes `done` for the subscribers with `content: config`, or for the others.
    fn changes(
        &self,
        all: &mut Vec<Notified>,
        datastore: &str,
        done: &[store::Done],
        config_only: bool,
    ) {
        // the places that the edit deleted before a change
        let mut gone: Vec<&[String]> = Vec::new();
        for d in done {
            self.change(all, datastore, d, &gone, config_only);
            if d.delete {
                gone.push(&d.path);
            }
        }
    }

    fn change(
        &self,
        all: &mut Vec<Notified>,
        datastore: &str,
        done: &store::Done,
        gone: &[&[String]],
        config_only: bool,
    ) {
        let (path, delete) = (done.path.as_slice(), done.delete);
        let payload = done.payload.clone();
        let targets = self.subs.matching(datastore, path);
        let targets: Vec<Sub> = targets
            .filter(|t| t.config_only == config_only)
            .cloned()
            .collect();
        let shown = self.shown(datastore, path);
        let store = &self.stores[datastore];
        let tagged = match (&payload, targets.iter().any(|t| t.tags || config_only)) {
            (Some(p), true) => Some(store.tagged(path, p)),
            _ => None,
        };
        let fresh = config::Fresh {
            now: store.stamped(),
            gone,
        };
        // the configuration of the change. With a delete, a node of the configuration.
        let config = match (store.schema(), config_only) {
            (Some(schema), true) => {
                config::of_change(schema, (store.tree(), fresh), path, delete, tagged.as_ref())
            }
            _ => Some((path.to_vec(), tagged.clone())),
        };
        let config = config.map(|(at, value)| {
            let (at, value) = match (store.schema(), value) {
                (Some(schema), Some(v)) => {
                    let (at, v) = config::from_ordered_list(schema, at, v);
                    (at, Some(v))
                }
                (_, value) => (at, value),
            };
            let value = value.map(|v| one_form(store.schema(), &at, v));
            (self.shown(datastore, &at), value)
        });
        for t in targets {
            let (shown, payload) = match (t.config_only, &config) {
                (true, None) => continue,
                (true, Some((at, value))) => (at.clone(), value.clone()),
                (false, _) if t.tags => (shown.clone(), tagged.clone()),
                (false, _) => (shown.clone(), payload.clone()),
            };
            let payload = match t.tags {
                true => payload,
                false => payload.as_ref().map(Value::untagged),
            };
            let cause = match t.loads {
                true => self.cause,
                false => Cause::Request,
            };
            all.push(Notified {
                conn: t.conn,
                sub: t.id,
                loads: t.loads,
                path: shown,
                delete,
                payload,
                cause,
                more: false,
            });
        }
    }

    /// Send a `change`. A payload that is too large for one message goes in parts
    /// (docs/ipc-design.md, "Content in parts").
    fn send_change(&mut self, out: &mut Vec<Out>, datastore: &str, c: Notified, now: Instant) {
        let (conn, limit) = (c.conn, self.frame_limit(c.conn));
        let datastore = datastore.to_owned();
        let make = move || change_messages(&datastore, c, limit);
        self.send_made(out, conn, make, now);
    }

    /// Send the subset of the schema of `datastore` for `pattern`, if there is a schema. A
    /// subset that is too large for one message goes in parts. `has` is the digest of the
    /// subset that the peer has.
    #[allow(clippy::too_many_arguments)]
    fn send_subset(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        sub: u64,
        datastore: &str,
        pattern: &str,
        has: &str,
        now: Instant,
    ) {
        let schema = self.stores.get(datastore).and_then(|s| s.schema());
        let Some(Ok(subset)) = schema.map(|s| s.subset(pattern)) else {
            return;
        };
        let nodes = match subset.get("nodes") {
            Some(nodes) => config::value_of(nodes),
            None => Value::List(Vec::new()),
        };
        let digest = digest_of(&crate::ipc::wire::emit(&nodes));
        let message = |nodes: Option<Value>, more: bool| {
            let digest = digest.clone();
            let notice = Notice::Schema {
                digest,
                nodes,
                more,
            };
            Message::Notify { reg: sub, notice }.to_bytes()
        };
        if digest == has {
            return self.send_bytes(out, conn, message(None, false), now);
        }
        // No subset nests too deep for the reader of a peer: `subset_fits` at the start of the hub.
        let limit = self.frame_limit(conn);
        let most = limit.min(split::PART_SIZE);
        let Value::List(all) = &nodes else {
            return;
        };
        let whole = message(Some(nodes.clone()), false);
        if whole.len() <= most {
            return self.send_bytes(out, conn, whole, now);
        }
        let around = message(Some(Value::List(Vec::new())), true).len();
        let mut budget = most.saturating_sub(around);
        loop {
            let groups = split::split_nodes(all, budget);
            let last = groups.len().saturating_sub(1);
            let parts: Vec<_> = groups
                .into_iter()
                .enumerate()
                .map(|(i, group)| message(Some(Value::List(group)), i < last))
                .collect();
            if parts.iter().all(|part| part.len() <= limit) {
                // The parts go into the send queue in one step, before the content of now.
                // A subset that takes more than half of the queue is not sent, so that it
                // does not close the connection. The subscription works without it.
                let total: usize = parts.iter().map(|part| part.len()).sum();
                let half = self.cfg.max_frame.saturating_mul(super::SEND_QUEUE_FRAMES) / 2;
                if total > half {
                    log::debug!(
                        "ydb hub: the subset of `{pattern}` is too large for the send queue"
                    );
                    return;
                }
                for part in parts {
                    self.send_bytes(out, conn, part, now);
                }
                return;
            }
            if budget == 0 {
                log::debug!(
                    "ydb hub: a node of the subset of `{pattern}` is too large for one message"
                );
                return;
            }
            budget /= 2;
        }
    }

    /// The subscription `sub` of `conn` to `pattern`, if the hub can accept it. This function
    /// has each check of a subscription and changes nothing. So a caller can do other work
    /// between the check and [`Hub::subscribe`], which cannot fail.
    pub(super) fn checked_sub(
        &self,
        conn: u64,
        sub: u64,
        datastore: &str,
        texts: &[String],
        tags: bool,
    ) -> Result<Sub, (Code, String)> {
        self.known(datastore)?;
        let mut patterns = Vec::new();
        for text in texts {
            let pat = path::parse_pattern(text).map_err(|e| (Code::BadValue, e))?;
            self.in_schema(datastore, &pat)?;
            patterns.push(pat);
        }
        if self.subs.has(conn, sub) {
            return Err((Code::BadValue, format!("subscription {sub} exists")));
        }
        Ok(Sub {
            conn,
            id: sub,
            datastore: datastore.to_owned(),
            patterns,
            texts: texts.to_vec(),
            tags,
            loads: false,
            config_only: false,
        })
    }

    /// Add `entry`, which is from [`Hub::checked_sub`], and answer the request `id`.
    pub(super) fn subscribe(
        &mut self,
        out: &mut Vec<Out>,
        id: u64,
        entry: Sub,
        options: SubOptions,
        now: Instant,
    ) {
        let SubOptions {
            initial,
            tags,
            schema,
        } = options;
        let (conn, sub, roots) = (entry.conn, entry.id, entry.roots());
        let (loads, nodes) = match entry.config_only && self.schema_for(&entry.datastore).is_some()
        {
            true => (entry.loads, Nodes::Config),
            false => (entry.loads, Nodes::All),
        };
        let datastore = &entry.datastore.clone();
        // The subset of the schema is for one pattern. A peer with more than one path
        // works as it does without a subset (docs/peer-schema-design.md).
        let one = match entry.texts.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        };
        self.subs.add(entry);
        self.reply(out, conn, Some(id), Ok::<_, Fault>(None), now);
        if let (Some(has), Some(pattern)) = (schema, one) {
            self.send_subset(out, conn, sub, datastore, &pattern, &has, now);
        }
        if initial {
            for root in &roots {
                let s = self.stores.get_mut(datastore).expect("known datastore");
                if let Some(v) = s.get_nodes(root, nodes) {
                    let v = if tags { s.tagged(root, &v) } else { v };
                    let v = match nodes {
                        Nodes::Config if tags => one_form(s.schema(), root, v),
                        Nodes::Config => one_form(s.schema(), root, v).untagged(),
                        _ => v,
                    };
                    let shown = self.shown(datastore, root);
                    let content = Notified {
                        conn,
                        sub,
                        loads,
                        path: shown,
                        delete: false,
                        payload: Some(v),
                        cause: Cause::Request,
                        more: false,
                    };
                    self.send_change(out, datastore, content, now);
                }
                // A new subscriber must learn which data is stale (the live
                // `stale` message reaches only those who subscribed before).
                for mark in s_marks(&self.stores, datastore, root) {
                    if self
                        .subs
                        .matching(datastore, &mark)
                        .any(|s| s.conn == conn && s.id == sub)
                    {
                        let notice = Notice::Stale {
                            datastore: datastore.to_owned(),
                            path: self.shown(datastore, &mark),
                        };
                        let m = Message::Notify { reg: sub, notice };
                        self.send(out, conn, &m, now);
                    }
                }
            }
            // the end of the content of now
            let synced = Message::Notify {
                reg: sub,
                notice: Notice::Synced,
            };
            self.send(out, conn, &synced, now);
        }
        if loads {
            self.tell_start(out, conn, sub, datastore, now);
        }
    }

    /// Answer `get`: the content that the hub holds at `path`, and the stale paths that
    /// touch it. Each peer can read. The hub first asks the owners for fresh data, if their
    /// registrations have `refresh_ms` (docs/pull-read-design.md).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn get(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: u64,
        datastore: &str,
        path_text: &str,
        (timeout_ms, wanted): (Option<u64>, Wanted),
        now: Instant,
    ) {
        let timeout = timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        let r = self
            .known(datastore)
            .and_then(|_| path::parse_path(path_text).map_err(|e| (Code::BadValue, e)))
            .and_then(|p| self.path_in_schema(datastore, &p).map(|_| p))
            .and_then(|p| match self.schema_for(datastore) {
                None if wanted.nodes != Nodes::All => {
                    let m = "`content` needs a datastore with a schema";
                    Err((Code::BadValue, m.to_owned()))
                }
                _ => Ok(p),
            })
            .and_then(|p| match timeout {
                1..=MAX_TIMEOUT_MS => Ok(p),
                _ => Err((
                    Code::BadValue,
                    format!("`timeout_ms` must be 1..{MAX_TIMEOUT_MS}"),
                )),
            });
        let p = match r {
            Ok(p) => p,
            Err((c, m)) => {
                self.send(out, conn, &reply_to(id, Err((c, m).into())), now);
                return;
            }
        };
        let deadline = now + Duration::from_millis(timeout);
        if self.ask_refresh(out, conn, id, datastore, (&p, wanted), deadline, now) {
            return;
        }
        self.send_content(out, conn, id, datastore, (&p, wanted), Vec::new(), now);
    }

    /// The reply to `get` `id`: the content of the datastore at `p` now.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn send_content(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: u64,
        datastore: &str,
        (p, wanted): (&[String], Wanted),
        unrefreshed: Vec<String>,
        now: Instant,
    ) {
        let p = p.to_vec();
        let stale = s_marks(&self.stores, datastore, &p)
            .iter()
            .map(|m| self.shown(datastore, m))
            .collect();
        let version = Some(self.version(datastore));
        let metadata = wanted
            .metadata
            .then(|| Box::new(self.metadata(datastore, &p, wanted.nodes)));
        let s = self.stores.get_mut(datastore).expect("known datastore");
        let reply = Reply {
            id,
            result: Ok(s.get_nodes(&p, wanted.nodes)),
            stale,
            version,
            detail: None,
            unrefreshed,
            warnings: Vec::new(),
            metadata,
        };
        let m = Message::Reply { to: None, reply };
        let max = self.frame_limit(conn);
        let make = move || {
            let bytes = m.to_bytes();
            if bytes.len() <= max {
                return vec![bytes];
            }
            let msg = format!("the answer is larger than {max} bytes");
            let e = (Code::BadValue, msg);
            vec![reply_to(id, Err(e.into())).to_bytes()]
        };
        self.send_made(out, conn, make, now);
    }

    /// The registrations of a peer, for `list_peers` (docs/ipc-design.md): the number, the
    /// datastore, the paths, the roles and, for an owner, the handles, the priority and
    /// `refresh_ms`.
    fn registrations(&self, peer: &str) -> Value {
        struct Entry {
            datastore: String,
            paths: Vec<String>,
            subscriber: bool,
            owner: Option<(Vec<&'static str>, i64, Option<u64>)>,
        }
        let names = |on: [(bool, &'static str); 2]| -> Vec<&'static str> {
            on.iter().filter(|(b, _)| *b).map(|(_, n)| *n).collect()
        };
        let mut all: std::collections::BTreeMap<u64, Entry> = Default::default();
        for o in self.owner_regs.of(peer) {
            let handles = names([(o.calls, "call"), (o.checks, "check")]);
            let entry = Entry {
                datastore: o.datastore.clone(),
                paths: match o.fixed() {
                    Some(p) => vec![path::to_string(&p)],
                    None => o.texts.clone(),
                },
                subscriber: false,
                owner: Some((handles, o.priority, o.refresh_ms)),
            };
            all.insert(o.reg, entry);
        }
        let conn = self.by_peer.get(peer).copied();
        for s in conn.into_iter().flat_map(|c| self.subs.on_conn(c)) {
            let entry = all.entry(s.id).or_insert_with(|| Entry {
                datastore: s.datastore.clone(),
                paths: s.texts.clone(),
                subscriber: false,
                owner: None,
            });
            entry.subscriber = true;
        }
        let texts = |l: &[&str]| Value::List(l.iter().map(|t| Value::scalar(*t)).collect());
        let list = all.into_iter().map(|(reg, e)| {
            let paths: Vec<&str> = e.paths.iter().map(String::as_str).collect();
            let mut roles = Vec::new();
            roles.extend(e.subscriber.then_some("subscriber"));
            roles.extend(e.owner.is_some().then_some("owner"));
            let mut m = vec![
                ("reg".to_string(), Value::scalar(reg)),
                ("datastore".into(), Value::scalar(&e.datastore)),
                ("paths".into(), texts(&paths)),
                ("roles".into(), texts(&roles)),
            ];
            if let Some((handles, priority, refresh_ms)) = e.owner {
                if !handles.is_empty() {
                    m.push(("handles".into(), texts(&handles)));
                }
                m.push(("priority".into(), Value::scalar(priority)));
                if let Some(ms) = refresh_ms {
                    m.push(("refresh_ms".into(), Value::scalar(ms)));
                }
            }
            Value::Map(m)
        });
        Value::List(list.collect())
    }

    /// Answer `list_peers`: all the peers, or those called `name`.
    pub(super) fn list_peers(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: u64,
        name: Option<String>,
        now: Instant,
    ) {
        let list: Vec<Value> = self
            .dir
            .list()
            .into_iter()
            .filter(|p| name.as_ref().is_none_or(|n| p.name == *n))
            .map(|p| {
                let Value::Map(mut m) = p.describe() else {
                    unreachable!()
                };
                m.push(("registrations".into(), self.registrations(&p.id)));
                Value::Map(m)
            })
            .collect();
        let peers = Value::Map(vec![("peers".into(), Value::List(list))]);
        self.send(out, conn, &reply_to(id, Ok(Some(peers))), now);
    }
}

/// A `change` for the subscription `sub` of `conn`.
struct Notified {
    conn: u64,
    sub: u64,
    loads: bool,
    path: String,
    delete: bool,
    payload: Option<Value>,
    cause: Cause,
    /// Another `change` of the same edit comes after it.
    more: bool,
}

/// The messages of a `change`. A payload that is too large for one message goes in parts
/// (docs/ipc-design.md, "Content in parts"). `limit` is the largest message of the
/// connection.
fn change_messages(datastore: &str, c: Notified, limit: usize) -> Vec<Arc<[u8]>> {
    let message = |payload: Option<Value>, more: bool| {
        let notice = Notice::Change {
            datastore: datastore.to_owned(),
            path: c.path.clone(),
            delete: c.delete,
            payload,
            more,
            cause: c.cause,
        };
        Message::Notify { reg: c.sub, notice }.to_bytes()
    };
    let most = limit.min(split::PART_SIZE);
    let whole = message(c.payload.clone(), c.more);
    let Some(payload) = c.payload.clone().filter(|_| whole.len() > most) else {
        return vec![whole];
    };
    let around = message(Some(Value::scalar("")), true).len();
    let budget = most.saturating_sub(around);
    let fits = |part: &Value| message(Some(part.clone()), true).len() <= limit;
    let mut parts = Vec::new();
    split::fit(&payload, budget, &fits, &mut parts);
    let last = parts.len().saturating_sub(1);
    // each part but the last tells that the next one comes
    let messages: Vec<Arc<[u8]>> = parts
        .into_iter()
        .enumerate()
        .map(|(i, part)| message(Some(part), i < last || c.more))
        .collect();
    // A value that no part can hold ends the connection. No part goes before it, so the
    // peer does not merge a part of the content.
    if messages.iter().any(|m| m.len() > limit) {
        return vec![whole];
    }
    messages
}

/// `value`, which is at `path`, with each name as the paths of the changes have it. A
/// subscriber of the configuration compares names of a payload with names of a path
/// (docs/storage-peer-design.md).
fn one_form(schema: Option<&SchemaSet>, path: &[String], value: Value) -> Value {
    let at = crate::path::Path::parse(&path::to_string(path)).ok();
    match (schema, at) {
        (Some(schema), Some(at)) => super::tags::with_schema_tags(schema, &at, &value),
        _ => value,
    }
}
