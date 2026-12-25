//! Named datastores (running, candidate, startup) over [`Ydb`].
//!
//! Follows the shape of NETCONF's datastore operations (RFC 6241 §7.5 `lock`,
//! §8.3.1 candidate: `commit`, `discard-changes`), read there: §7.5 and §8.3.1 only.
//! Differences and additions are marked in `docs/yang-datastore-design.md`.
//!
//! * **Transactions** are whole-store or subtree. [`Yangdb::transaction`] runs a
//!   closure on one store: if it fails, or the result is invalid, the store is
//!   restored; otherwise the change is logged as one unit.
//! * **Locks** belong to a session. A lock covers a whole store or a subtree
//!   (RFC 5717 partial lock). A write is refused when another session holds
//!   a lock on the same store whose path contains, or lies under, the written path.
//! * **Validation**: `running` and `startup` are validated after every change and
//!   restored when invalid; `candidate` may be incomplete until `validate` or `commit`.
//! * **Persistence** (optional, [`Yangdb::open`]): a snapshot file per store plus a
//!   log with one line per transaction; `open` loads the snapshot and replays the log;
//!   [`Yangdb::checkpoint`] writes a new snapshot and empties the log.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path as FsPath, PathBuf};

use serde_json::{json, Value as J};

use crate::change::{Change, Op};
use crate::db::Ydb;
use crate::error::{Error, Result};
use crate::node::{Node, Value};
use crate::path::{Expr, Path, Seg};
use crate::schema::{Issue, SchemaSet};

/// The three datastores (RFC 8342 names).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Store {
    /// The configuration in use.
    Running,
    /// A working copy that is applied by `commit`.
    Candidate,
    /// The configuration loaded at start.
    Startup,
}

impl Store {
    const ALL: [Store; 3] = [Store::Running, Store::Candidate, Store::Startup];

    /// `running`, `candidate` or `startup`.
    pub fn name(self) -> &'static str {
        match self {
            Store::Running => "running",
            Store::Candidate => "candidate",
            Store::Startup => "startup",
        }
    }

    /// Candidate may be incomplete; the others are always valid.
    fn always_valid(self) -> bool {
        self != Store::Candidate
    }
}

/// A lock held by a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockInfo {
    /// The lock id, unique among all held locks (RFC 5717 `lock-id`).
    pub id: u32,
    /// The holder.
    pub session: String,
    /// The locked store.
    pub store: Store,
    /// The locked subtree; the root path locks the whole store.
    pub path: Path,
}

struct Persist {
    dir: PathBuf,
}

/// The datastores of one device or process.
pub struct Yangdb {
    stores: BTreeMap<Store, Ydb>,
    locks: Vec<LockInfo>,
    next_lock: u32,
    persist: Option<Persist>,
    seq: u64,
}

/// What an [`Edit`] does (RFC 6241 §7.2, gNMI §3.4.4; docs/yangdb-apply-design.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditOp {
    /// Merge the value at the path; create the parents.
    Merge,
    /// Delete the node at the path if it exists, then write the value there.
    Replace,
    /// Like `Merge`, but the node must not exist (`data-exists`).
    Create,
    /// Delete the nodes at the path; there must be some (`data-missing`).
    Delete,
    /// Delete the nodes at the path; a missing node is no error.
    Remove,
    /// Change nothing; the node must exist (`data-missing`).
    None,
}

/// The `insert` attribute of NETCONF (RFC 7950 §7.8.6): where an entry of an
/// `ordered-by user` list goes. For a list, the text of `Before` and `After` is the key
/// predicates of the entry that is named (`[name=ann]`). For a leaf-list it is the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Insert {
    /// At the start.
    First,
    /// At the end.
    Last,
    /// Before the entry that is named.
    Before(String),
    /// After the entry that is named.
    After(String),
}

/// One step of [`Yangdb::apply`]: an operation, a path and, for `Merge`, `Replace` and
/// `Create`, a YAML value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    /// Where to put the entry of an `ordered-by user` list or leaf-list (RFC 7950 §7.8.6,
    /// §7.7.9); `None` leaves the order alone.
    pub insert: Option<Insert>,
    /// What to do.
    pub op: EditOp,
    /// The path (`/` is the whole store).
    pub path: String,
    /// The value, for `Merge`, `Replace` and `Create` only.
    pub yaml: Option<String>,
}

impl Edit {
    fn with(op: EditOp, path: &str, yaml: Option<&str>) -> Edit {
        Edit {
            insert: None,
            op,
            path: path.to_owned(),
            yaml: yaml.map(str::to_owned),
        }
    }
    /// The same edit with an `insert` place. Only `Merge`, `Replace` and `Create` take it.
    pub fn with_insert(mut self, insert: Insert) -> Edit {
        self.insert = Some(insert);
        self
    }
    /// A `Merge` of `yaml` at `path`.
    pub fn merge(path: &str, yaml: &str) -> Edit {
        Edit::with(EditOp::Merge, path, Some(yaml))
    }
    /// A `Replace` of the node at `path` by `yaml`.
    pub fn replace(path: &str, yaml: &str) -> Edit {
        Edit::with(EditOp::Replace, path, Some(yaml))
    }
    /// A `Create` of `yaml` at `path`.
    pub fn create(path: &str, yaml: &str) -> Edit {
        Edit::with(EditOp::Create, path, Some(yaml))
    }
    /// A `Delete` of the nodes at `path`.
    pub fn delete(path: &str) -> Edit {
        Edit::with(EditOp::Delete, path, None)
    }
    /// A `Remove` of the nodes at `path`.
    pub fn remove(path: &str) -> Edit {
        Edit::with(EditOp::Remove, path, None)
    }
    /// A `None` check that the node at `path` exists.
    pub fn none(path: &str) -> Edit {
        Edit::with(EditOp::None, path, None)
    }
}

/// The area that an edit touches, for the lock check: the path itself, or for a path with a
/// wildcard the part before the first wildcard (gNMI §3.4.6 allows a wildcard in `delete`).
fn scope(path: &str) -> Result<Path> {
    Ok(Expr::parse(path)?.concrete_prefix())
}

fn is_root(path: &str) -> Result<bool> {
    Ok(Expr::parse(path)?.steps.is_empty())
}

fn exists(db: &mut Ydb, path: &str) -> Result<bool> {
    if is_root(path)? {
        return Ok(!db.root().is_empty());
    }
    Ok(!db.query(path)?.is_empty())
}

fn write_at(db: &mut Ydb, path: &str, yaml: &str) -> Result<()> {
    if norm(path)?.is_empty() {
        db.write(yaml)
    } else {
        db.write_at(path, yaml).map(|_| ())
    }
}

fn delete_at(db: &mut Ydb, path: &str) -> Result<usize> {
    if is_root(path)? {
        let n = usize::from(!db.root().is_empty());
        db.clear();
        Ok(n)
    } else {
        db.remove(path)
    }
}

/// Where an ordered edit works: an entry of an `ordered-by user` list (the path names the
/// entry), or the values of an `ordered-by user` leaf-list (the path names the leaf-list).
enum Slot {
    Entry { list: Path, key: String },
    Values(Path),
}

fn slot_of(db: &Ydb, e: &Edit, path: &Path) -> Result<Option<Slot>> {
    let unordered = || {
        Error::UnknownAttribute(format!(
            "`{}` is not an `ordered-by user` list or leaf-list",
            e.path
        ))
    };
    let slot = match path.segments().last() {
        Some(s @ Seg::Keys(_)) if db.order_at(&path.parent()) == Some((true, true)) => {
            Some(Slot::Entry {
                list: path.parent(),
                key: s.as_key().into_owned(),
            })
        }
        _ if db.order_at(path) == Some((false, true)) => Some(Slot::Values(path.clone())),
        _ => None,
    };
    match (&slot, &e.insert) {
        (None, Some(_)) => Err(unordered()),
        (Some(Slot::Entry { list, key }), Some(Insert::Before(r) | Insert::After(r))) => {
            let rk = ref_key(r)?;
            let has = |k: &str| match db.root().at_path(list).map(|n| &n.value) {
                Some(Value::OMap(m)) => m.contains_key(k),
                _ => false,
            };
            if rk == *key || !has(&rk) {
                return Err(Error::BadAttribute(format!(
                    "the entry `{r}` does not exist in `{list}`"
                )));
            }
            Ok(slot)
        }
        (Some(Slot::Values(p)), Some(Insert::Before(r) | Insert::After(r))) => {
            let has = db
                .root()
                .at_path(p)
                .is_some_and(|n| n.children().any(|(_, c)| c.as_str() == Some(r.as_str())));
            if !has {
                return Err(Error::BadAttribute(format!(
                    "the value `{r}` does not exist in `{p}`"
                )));
            }
            Ok(slot)
        }
        _ => Ok(slot),
    }
}

/// The internal key of the entry that the key predicates `[k=v]` name.
fn ref_key(r: &str) -> Result<String> {
    Path::parse(&format!("/x{r}"))
        .ok()
        .and_then(|p| match p.segments() {
            [_, s @ Seg::Keys(_)] => Some(s.as_key().into_owned()),
            _ => None,
        })
        .ok_or_else(|| Error::BadAttribute(format!("`{r}` is not key predicates like `[name=a]`")))
}

fn node_mut<'a>(n: &'a mut Node, p: &Path) -> Option<&'a mut Node> {
    p.segments().iter().try_fold(n, |n, s| match &mut n.value {
        Value::Map(m) => m.get_mut(s.as_key().as_ref()),
        Value::OMap(m) => m.get_mut(s.as_key().as_ref()),
        Value::Seq(q) => q.get_mut(s.as_index()?),
        Value::Scalar(_) => None,
    })
}

/// Put `item` (a position in a list of `len` items, where `named` is the position of the
/// entry that `Before` or `After` names, after `item` left the list) as `at` says.
fn target_pos(at: &Insert, len: usize, named: Option<usize>) -> usize {
    match at {
        Insert::First => 0,
        Insert::Last => len,
        Insert::Before(_) => named.unwrap_or(len),
        Insert::After(_) => named.map_or(len, |i| i + 1),
    }
}

fn place(
    db: &mut Ydb,
    slot: &Slot,
    at: Option<&Insert>,
    was: Option<usize>,
    yaml: &str,
) -> Result<()> {
    let mut root = db.root().clone();
    match slot {
        Slot::Entry { list, key } => {
            let Some(Node {
                value: Value::OMap(m),
                ..
            }) = node_mut(&mut root, list)
            else {
                return Ok(());
            };
            let Some((k, v)) = m.shift_remove_entry(key) else {
                return Ok(());
            };
            let pos = match at {
                Some(a @ (Insert::Before(r) | Insert::After(r))) => {
                    target_pos(a, m.len(), m.get_index_of(&ref_key(r)?))
                }
                Some(a) => target_pos(a, m.len(), None),
                None => was.unwrap_or(m.len()).min(m.len()),
            };
            m.shift_insert(pos, k, v);
        }
        Slot::Values(p) => {
            let Some(at) = at else { return Ok(()) };
            let given = Node::from_yaml(yaml)?;
            let values: Vec<String> = match given.as_str() {
                Some(s) => vec![s.to_owned()],
                None => given
                    .children()
                    .filter_map(|(_, c)| c.as_str().map(str::to_owned))
                    .collect(),
            };
            let Some(Node {
                value: Value::Seq(q),
                ..
            }) = node_mut(&mut root, p)
            else {
                return Ok(());
            };
            for v in values {
                let Some(i) = q.iter().position(|c| c.as_str() == Some(v.as_str())) else {
                    continue;
                };
                let item = q.remove(i).unwrap();
                let named = match at {
                    Insert::Before(r) | Insert::After(r) => {
                        q.iter().position(|c| c.as_str() == Some(r.as_str()))
                    }
                    _ => None,
                };
                q.insert(target_pos(at, q.len(), named), item);
            }
        }
    }
    db.set_root(root);
    Ok(())
}

fn apply_edit(db: &mut Ydb, e: &Edit) -> Result<()> {
    let yaml = e.yaml.as_deref().unwrap_or("");
    let ordered = matches!(e.op, EditOp::Merge | EditOp::Replace | EditOp::Create);
    let slot = if ordered {
        slot_of(db, e, &norm(&e.path)?)?
    } else {
        None
    };
    // `replace` and `merge` of an existing entry without `insert` keep its place (RFC 7950 §7.8.6)
    let was = match &slot {
        Some(Slot::Entry { list, key }) => match db.root().at_path(list).map(|n| &n.value) {
            Some(Value::OMap(m)) => m.get_index_of(key),
            _ => None,
        },
        _ => None,
    };
    let r = match e.op {
        EditOp::Merge => write_at(db, &e.path, yaml),
        EditOp::Replace if db.is_value(&e.path) => {
            db.drop_metadata(&e.path)?;
            write_at(db, &e.path, yaml)
        }
        EditOp::Replace => {
            delete_at(db, &e.path)?;
            write_at(db, &e.path, yaml)
        }
        EditOp::Create => {
            if exists(db, &e.path)? {
                return Err(Error::DataExists(e.path.clone()));
            }
            write_at(db, &e.path, yaml)
        }
        _ => return apply_plain(db, e),
    };
    r?;
    match &slot {
        Some(s) => place(db, s, e.insert.as_ref(), was, yaml),
        None => Ok(()),
    }
}

fn apply_plain(db: &mut Ydb, e: &Edit) -> Result<()> {
    match e.op {
        EditOp::Merge | EditOp::Replace | EditOp::Create => unreachable!(),
        EditOp::Delete => match delete_at(db, &e.path)? {
            0 => Err(Error::DataMissing(e.path.clone())),
            _ => Ok(()),
        },
        EditOp::Remove => delete_at(db, &e.path).map(|_| ()),
        EditOp::None => {
            if exists(db, &e.path)? {
                Ok(())
            } else {
                Err(Error::DataMissing(e.path.clone()))
            }
        }
    }
}

fn norm(p: &str) -> Result<Path> {
    if p.is_empty() || p == "/" || p == "." {
        Ok(Path::root())
    } else {
        Path::parse(p)
    }
}

/// What a modification must clean up (RFC 7950 §8.2, §8.3.2), given the tree `before`:
/// - when it creates data in a case of a choice, the data of the other cases is deleted;
/// - a node whose `when` the modification made false is deleted;
/// - data the request itself wrote under a false `when` is refused (`unknown-element`).
///
/// Nodes with a false `when` before the request, and several cases that all changed,
/// are left for validation to report.
///
/// Returns the paths that it deleted.
pub(crate) fn settle(db: &mut Ydb, before: &Node) -> Result<Vec<Path>> {
    let mut req = Vec::new();
    diff_nodes(before, db.root(), &Path::root(), &mut req);
    let touched = |p: &Path| req.iter().any(|c| overlaps(&c.path, p));
    let pre: Vec<Path> = match db.schema() {
        Some(s) => s.nodes_with_false_when(before),
        None => return Ok(Vec::new()),
    };
    let mut deleted = Vec::new();
    for _ in 0..32 {
        let (conflicts, falses) = {
            let s = db.schema().expect("checked above");
            (
                s.case_conflicts(db.root()),
                s.nodes_with_false_when(db.root()),
            )
        };
        let mut changed = false;
        for groups in conflicts {
            let new: Vec<usize> = (0..groups.len())
                .filter(|&i| groups[i].iter().any(&touched))
                .collect();
            if let [keep] = new[..] {
                for (i, g) in groups.iter().enumerate() {
                    if i != keep {
                        for p in g {
                            db.remove(&p.to_string())?;
                            deleted.push(p.clone());
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            continue;
        }
        for p in falses {
            if pre.contains(&p) {
                continue;
            }
            if touched(&p) {
                let msg = "`when` is false, the node cannot be created or changed \
                           (RFC 7950 §8.3.2)";
                return Err(Error::Constraint(Box::new(Issue::new(
                    p,
                    "unknown-element",
                    msg,
                ))));
            }
            db.remove(&p.to_string())?;
            deleted.push(p);
            changed = true;
        }
        if !changed {
            break;
        }
    }
    Ok(deleted)
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

impl Yangdb {
    /// Three empty stores, each with its own copy of the schema `build` makes.
    pub fn new(build: impl Fn() -> SchemaSet) -> Yangdb {
        let mut stores = BTreeMap::new();
        for s in Store::ALL {
            let mut db = Ydb::new(s.name());
            db.set_schema(build());
            stores.insert(s, db);
        }
        Yangdb {
            stores,
            locks: Vec::new(),
            next_lock: 1,
            persist: None,
            seq: 0,
        }
    }

    /// Stores kept in `dir`: each store's snapshot (`<name>.yaml`) is loaded and its
    /// log (`<name>.log`) replayed. A last log line that is cut off (a crash while
    /// writing) is ignored. Changes from now on are appended to the logs.
    pub fn open(dir: impl AsRef<FsPath>, build: impl Fn() -> SchemaSet) -> Result<Yangdb> {
        let dir = dir.as_ref().to_path_buf();
        std::fs::create_dir_all(&dir)?;
        let mut ds = Yangdb::new(build);
        for s in Store::ALL {
            let snap = dir.join(format!("{}.yaml", s.name()));
            if snap.exists() {
                load_snapshot(ds.db_mut(s), &std::fs::read_to_string(&snap)?)?;
            }
            let log = dir.join(format!("{}.log", s.name()));
            if log.exists() {
                for line in std::fs::read_to_string(&log)?.lines() {
                    let Ok(rec) = serde_json::from_str::<J>(line) else {
                        break; // a torn last line
                    };
                    replay(ds.db_mut(s), &rec)?;
                    ds.seq = ds.seq.max(rec["seq"].as_u64().unwrap_or(0));
                }
            }
        }
        ds.persist = Some(Persist { dir });
        Ok(ds)
    }

    fn db(&self, s: Store) -> &Ydb {
        &self.stores[&s]
    }

    fn db_mut(&mut self, s: Store) -> &mut Ydb {
        self.stores.get_mut(&s).expect("all stores exist")
    }

    /// `error` as the `rpc-error` of RFC 6241 §4.3.
    pub fn rpc_error(&self, error: &Error) -> crate::RpcError {
        crate::RpcError::new(self.db(Store::Running).schema(), error)
    }

    // -- reading -------------------------------------------------------------------

    /// The whole data tree of a store.
    pub fn root(&self, s: Store) -> &Node {
        self.db(s).root()
    }

    /// The scalar at `path` in a store.
    pub fn get(&mut self, s: Store, path: &str) -> Option<String> {
        self.db_mut(s).get(path)
    }

    /// Problems in a store's data (schema checks, `must`, mandatory, ...).
    pub fn validate(&self, s: Store) -> Vec<Issue> {
        self.db(s).validate()
    }

    /// The changes that turn store `from` into store `to`, optionally only below `at`.
    pub fn diff(&self, from: Store, to: Store, at: &str) -> Result<Vec<Change>> {
        let at = norm(at)?;
        let (a, b) = (self.root(from).at_path(&at), self.root(to).at_path(&at));
        let mut out = Vec::new();
        match (a, b) {
            (None, None) => {}
            (Some(a), None) => out.push(change(Op::Delete, &at, Some(a), None)),
            (None, Some(b)) => out.push(change(Op::Create, &at, None, Some(b))),
            (Some(a), Some(b)) => diff_nodes(a, b, &at, &mut out),
        }
        Ok(out)
    }

    // -- locks -----------------------------------------------------------------------

    /// Locks held now.
    pub fn locks(&self) -> &[LockInfo] {
        &self.locks
    }

    /// Lock a whole store (RFC 6241 §7.5) and return the lock id. Fails with
    /// `LockDenied` when any lock, of any session, covers part of the store.
    pub fn lock(&mut self, session: &str, s: Store) -> Result<u32> {
        self.lock_subtree(session, s, "/", None)
    }

    /// Lock a subtree of a store and return the lock id (RFC 5717 `partial-lock`).
    /// `id` is used as the lock id if given (it must not be held by any lock);
    /// otherwise one is generated. Fails with `LockDenied` when:
    /// - a whole-store lock exists on the store, whoever holds it (§2.4.1: also the
    ///   requester's own), or `path` is the root and any lock exists;
    /// - another session's lock overlaps `path`.
    ///
    /// Overlapping subtree locks of the same session are allowed (§2.4.1).
    pub fn lock_subtree(
        &mut self,
        session: &str,
        s: Store,
        path: &str,
        id: Option<u32>,
    ) -> Result<u32> {
        let p = norm(path)?;
        let whole = p == Path::root();
        if let Some(l) = self.locks.iter().find(|l| {
            l.store == s
                && (whole
                    || l.path == Path::root()
                    || (l.session != session && overlaps(&l.path, &p)))
        }) {
            return Err(Error::LockDenied {
                owner: l.session.clone(),
                message: format!("{} {} is locked (lock {})", s.name(), l.path, l.id),
            });
        }
        let id = match id {
            Some(i) if self.locks.iter().any(|l| l.id == i) => {
                return Err(Error::InvalidValue(format!(
                    "lock id {i} is already in use"
                )))
            }
            Some(i) => i,
            None => {
                while self.locks.iter().any(|l| l.id == self.next_lock) {
                    self.next_lock = self.next_lock.wrapping_add(1);
                }
                self.next_lock
            }
        };
        self.next_lock = id.wrapping_add(1);
        self.locks.push(LockInfo {
            id,
            session: session.to_owned(),
            store: s,
            path: p,
        });
        Ok(id)
    }

    /// Release the whole-store lock of this session.
    pub fn unlock(&mut self, session: &str, s: Store) -> Result<()> {
        let id = self
            .locks
            .iter()
            .find(|l| l.session == session && l.store == s && l.path == Path::root())
            .map(|l| l.id);
        match id {
            Some(id) => self.unlock_id(session, id),
            None => Err(Error::InvalidValue(format!(
                "session `{session}` holds no whole-store lock on {}",
                s.name()
            ))),
        }
    }

    /// Release the lock `id` (RFC 5717 `partial-unlock`); only that lock is removed,
    /// others of the session that overlap it stay. `InvalidValue` when the session
    /// does not own a lock with this id (§2.4.2).
    pub fn unlock_id(&mut self, session: &str, id: u32) -> Result<()> {
        let n = self.locks.len();
        self.locks.retain(|l| !(l.session == session && l.id == id));
        if self.locks.len() == n {
            return Err(Error::InvalidValue(format!(
                "session `{session}` owns no lock {id}"
            )));
        }
        Ok(())
    }

    /// Release every lock of a session (its session ended).
    pub fn release(&mut self, session: &str) -> usize {
        let n = self.locks.len();
        self.locks.retain(|l| l.session != session);
        n - self.locks.len()
    }

    /// Refuse a write to `p` when another session's lock overlaps it (`InUse`).
    fn check_free(&self, session: &str, s: Store, p: &Path) -> Result<()> {
        match self
            .locks
            .iter()
            .find(|l| l.store == s && l.session != session && overlaps(&l.path, p))
        {
            Some(l) => Err(Error::InUse(format!(
                "{} {} is locked by session `{}` (lock {})",
                s.name(),
                l.path,
                l.session,
                l.id
            ))),
            None => Ok(()),
        }
    }

    // -- changing --------------------------------------------------------------------

    /// Run `f` on a store as one transaction touching `at` (the root for the whole
    /// store). Refused when another session's lock overlaps `at`. If `f` fails, or
    /// the result is invalid (for `running` and `startup`), the store is restored and
    /// the error returned; otherwise the changes are logged and returned.
    pub fn transaction<F>(&mut self, session: &str, s: Store, at: &str, f: F) -> Result<Vec<Change>>
    where
        F: FnOnce(&mut Ydb) -> Result<()>,
    {
        let at = norm(at)?;
        self.check_free(session, s, &at)?;
        self.run_in(s, f)
    }

    fn run_in<F>(&mut self, s: Store, f: F) -> Result<Vec<Change>>
    where
        F: FnOnce(&mut Ydb) -> Result<()>,
    {
        let before = self.db(s).root().clone();
        let db = self.db_mut(s);
        let mut res = f(db);
        if res.is_ok() {
            res = settle(db, &before).map(|_| ());
        }
        if res.is_ok() && s.always_valid() {
            if let Some(i) = db.validate().first() {
                res = Err(Error::Constraint(Box::new(i.clone())));
            }
        }
        let changes = match res {
            Ok(()) => {
                let mut c = Vec::new();
                diff_nodes(&before, self.db(s).root(), &Path::root(), &mut c);
                c
            }
            Err(e) => {
                self.db_mut(s).set_root(before);
                return Err(e);
            }
        };
        if let Err(e) = self.log(s, &changes) {
            self.db_mut(s).set_root(before);
            return Err(e);
        }
        Ok(changes)
    }

    /// Merge a YAML document at `at` (a transaction on `at`).
    pub fn edit(&mut self, session: &str, s: Store, at: &str, yaml: &str) -> Result<Vec<Change>> {
        let a = at.to_owned();
        self.transaction(session, s, at, move |db| {
            if norm(&a)?.is_empty() {
                db.write(yaml)
            } else {
                db.write_at(&a, yaml).map(|_| ())
            }
        })
    }

    /// Remove the nodes `path` selects (a transaction on that path).
    pub fn remove(&mut self, session: &str, s: Store, path: &str) -> Result<Vec<Change>> {
        let p = path.to_owned();
        self.transaction(session, s, path, move |db| db.remove(&p).map(|_| ()))
    }

    /// Run `edits` in order as one transaction on the store `s` (docs/yangdb-apply-design.md).
    /// If one edit fails, the store keeps its state from before the call. Another
    /// session's lock on the path of an edit refuses the request.
    pub fn apply(&mut self, session: &str, s: Store, edits: &[Edit]) -> Result<Vec<Change>> {
        for e in edits {
            let needs = matches!(e.op, EditOp::Merge | EditOp::Replace | EditOp::Create);
            if !needs && e.insert.is_some() {
                return Err(Error::InvalidValue(format!(
                    "{:?} at `{}` does not take an insert place",
                    e.op, e.path
                )));
            }
            if needs != e.yaml.is_some() {
                return Err(Error::InvalidValue(format!(
                    "{:?} at `{}` {} a value",
                    e.op,
                    e.path,
                    if needs { "needs" } else { "does not take" }
                )));
            }
            self.check_free(session, s, &scope(&e.path)?)?;
        }
        let edits = edits.to_vec();
        self.run_in(s, move |db| {
            for e in &edits {
                apply_edit(db, e)?;
            }
            Ok(())
        })
    }

    /// The gNMI `union_replace` (docs/yangdb-apply-design.md): replace the whole store `s`
    /// by the union of `updates`, each a path and a YAML value. It is one transaction. If two
    /// updates set one leaf to two values, the call gives [`Error::Conflict`] and the store
    /// keeps its state. The same value twice is no conflict, and the values of a leaf-list
    /// are joined. Another session's lock on the store refuses the request.
    pub fn union_replace(
        &mut self,
        session: &str,
        s: Store,
        updates: &[(&str, &str)],
    ) -> Result<Vec<Change>> {
        self.check_free(session, s, &Path::root())?;
        let updates: Vec<(String, String)> = updates
            .iter()
            .map(|(p, y)| (p.to_string(), y.to_string()))
            .collect();
        self.run_in(s, move |db| {
            delete_at(db, "/")?;
            for (path, yaml) in &updates {
                let before = db.root().clone();
                write_at(db, path, yaml)?;
                let mut changes = Vec::new();
                diff_nodes(&before, db.root(), &Path::root(), &mut changes);
                if let Some(c) = changes.iter().find(|c| {
                    c.op == Op::Replace
                        && matches!((&c.old, &c.new), (Some(o), Some(n))
                            if o.is_scalar() && n.is_scalar() && o.as_str() != n.as_str())
                }) {
                    return Err(Error::Conflict(format!(
                        "`{}` is set to `{}` and to `{}`",
                        c.path,
                        c.old.as_ref().and_then(Node::as_str).unwrap_or(""),
                        c.new.as_ref().and_then(Node::as_str).unwrap_or("")
                    )));
                }
            }
            Ok(())
        })
    }

    /// Replace the whole store `to` with the content of `from` (`copy-config`).
    pub fn copy(&mut self, session: &str, from: Store, to: Store) -> Result<Vec<Change>> {
        self.copy_subtree(session, from, to, "/")
    }

    /// Replace the subtree `path` of `to` with that of `from`; a subtree missing in
    /// `from` is removed from `to`.
    pub fn copy_subtree(
        &mut self,
        session: &str,
        from: Store,
        to: Store,
        path: &str,
    ) -> Result<Vec<Change>> {
        let p = norm(path)?;
        let src = self.root(from).at_path(&p).cloned();
        let text = path.to_owned();
        self.transaction(session, to, path, move |db| match (src, p.is_empty()) {
            (Some(n), true) => {
                db.set_root(n);
                Ok(())
            }
            (None, true) => {
                db.set_root(Node::map());
                Ok(())
            }
            (src, false) => {
                if db.root().at_path(&p).is_some() {
                    db.remove(&text)?;
                }
                match src {
                    Some(n) => db.put(&text, n).map(|_| ()),
                    None => Ok(()),
                }
            }
        })
    }

    /// Validate the candidate, then make running equal to it (RFC 6241 §8.3.1
    /// `commit`). Refused while another session holds any lock on running.
    pub fn commit(&mut self, session: &str) -> Result<Vec<Change>> {
        self.commit_subtree(session, "/")
    }

    /// As `commit`, for the subtree `path` only. Refused while another session's lock
    /// on running overlaps `path`.
    pub fn commit_subtree(&mut self, session: &str, path: &str) -> Result<Vec<Change>> {
        if let Some(i) = self.validate(Store::Candidate).first() {
            return Err(Error::Constraint(Box::new(i.clone())));
        }
        self.copy_subtree(session, Store::Candidate, Store::Running, path)
    }

    /// Make candidate equal to running again (`discard-changes`).
    pub fn discard(&mut self, session: &str) -> Result<Vec<Change>> {
        self.copy(session, Store::Running, Store::Candidate)
    }

    /// As `discard`, for the subtree `path` only.
    pub fn discard_subtree(&mut self, session: &str, path: &str) -> Result<Vec<Change>> {
        self.copy_subtree(session, Store::Running, Store::Candidate, path)
    }

    // -- files -----------------------------------------------------------------------

    /// Write a store's data to `file` as YAML (atomically: a temporary file, then rename).
    pub fn save(&self, s: Store, file: impl AsRef<FsPath>) -> Result<()> {
        write_atomic(file.as_ref(), &snapshot_text(self.root(s)))
    }

    /// Replace a store with the YAML in `file` (a whole-store transaction).
    pub fn load(
        &mut self,
        session: &str,
        s: Store,
        file: impl AsRef<FsPath>,
    ) -> Result<Vec<Change>> {
        let text = std::fs::read_to_string(file)?;
        self.transaction(session, s, "/", move |db| load_snapshot(db, &text))
    }

    // -- persistence -----------------------------------------------------------------

    fn log(&mut self, s: Store, changes: &[Change]) -> Result<()> {
        let Some(p) = &self.persist else {
            return Ok(());
        };
        if changes.is_empty() {
            return Ok(());
        }
        self.seq += 1;
        let rec = json!({
            "seq": self.seq,
            "changes": changes.iter().map(|c| json!({
                "op": c.op.as_char().to_string(),
                "path": c.path.to_string(),
                "new": c.new.as_ref().map(Node::to_yaml),
            })).collect::<Vec<_>>(),
        });
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p.dir.join(format!("{}.log", s.name())))?;
        writeln!(f, "{rec}")?;
        f.sync_data()?;
        Ok(())
    }

    /// Write a new snapshot of every store and empty the logs. A crash between the
    /// two steps only replays changes that the snapshot already has, which is harmless.
    pub fn checkpoint(&mut self) -> Result<()> {
        let Some(p) = &self.persist else {
            return Err(Error::Validation(
                "the datastores are not persistent (use open)".into(),
            ));
        };
        let dir = p.dir.clone();
        for s in Store::ALL {
            write_atomic(
                &dir.join(format!("{}.yaml", s.name())),
                &snapshot_text(self.root(s)),
            )?;
            std::fs::write(dir.join(format!("{}.log", s.name())), "")?;
        }
        Ok(())
    }
}

fn snapshot_text(root: &Node) -> String {
    if root.is_empty() {
        "{}\n".to_owned()
    } else {
        root.to_yaml()
    }
}

fn load_snapshot(db: &mut Ydb, text: &str) -> Result<()> {
    db.clear();
    db.write(text)
}

fn write_atomic(file: &FsPath, text: &str) -> Result<()> {
    let tmp = file.with_extension("tmp");
    {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, file)?;
    Ok(())
}

fn replay(db: &mut Ydb, rec: &J) -> Result<()> {
    let Some(cs) = rec["changes"].as_array() else {
        return Err(Error::Validation("log record has no changes".into()));
    };
    for c in cs {
        let path = c["path"].as_str().unwrap_or(".");
        let root = path == ".";
        match c["op"].as_str() {
            Some("d") => {
                if root {
                    db.set_root(Node::map());
                } else if db.root().at_path(&Path::parse(path)?).is_some() {
                    db.remove(path)?;
                }
            }
            Some("c" | "r") => {
                let n = Node::from_yaml(c["new"].as_str().unwrap_or("~"))?;
                if root {
                    db.set_root(n);
                } else {
                    if db.root().at_path(&Path::parse(path)?).is_some() {
                        db.remove(path)?;
                    }
                    db.put(path, n)?;
                }
            }
            other => {
                return Err(Error::Validation(format!(
                    "log record has operation {other:?}"
                )))
            }
        }
    }
    Ok(())
}

fn change(op: Op, path: &Path, old: Option<&Node>, new: Option<&Node>) -> Change {
    Change {
        op,
        path: path.clone(),
        old: old.cloned(),
        new: new.cloned(),
    }
}

/// Changes from `a` to `b`, below `at`. A sequence without keys is compared as a whole.
fn diff_nodes(a: &Node, b: &Node, at: &Path, out: &mut Vec<Change>) {
    if a.is_scalar() && b.is_scalar() {
        if a.as_str() != b.as_str() || a.tag() != b.tag() {
            out.push(change(Op::Replace, at, Some(a), Some(b)));
        }
        return;
    }
    let positional = a
        .entries()
        .next()
        .is_some_and(|(s, _)| matches!(s, crate::path::Seg::Index(_)))
        || b.entries()
            .next()
            .is_some_and(|(s, _)| matches!(s, crate::path::Seg::Index(_)));
    if a.is_branch() && b.is_branch() && !positional {
        // Deleted entries last-first, so replaying them keeps indexes valid.
        for (seg, an) in a.entries().rev() {
            if b.child(&seg).is_none() {
                out.push(change(Op::Delete, &at.join(seg), Some(an), None));
            }
        }
        for (seg, bn) in b.entries() {
            match a.child(&seg) {
                None => out.push(change(Op::Create, &at.join(seg), None, Some(bn))),
                Some(an) => diff_nodes(an, bn, &at.join(seg), out),
            }
        }
    } else if a.to_yaml() != b.to_yaml() {
        out.push(change(Op::Replace, at, Some(a), Some(b)));
    }
}
