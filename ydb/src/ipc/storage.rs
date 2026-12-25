//! A peer that saves the configuration of a datastore (docs/storage-peer-design.md).
//!
//! It keeps two trees: the wanted configuration, which the file has, and the configuration
//! of the hub. A change of a peer goes into both. A load goes into the second one only, and
//! then one edit makes it the same as the first one.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path as FilePath, PathBuf};
use std::time::{Duration, Instant};

use super::delta::PRESENCE_TAG;
use super::hub::load::differing;
use super::hub::path::{self, parse_path, parse_pattern, relevant, to_string, Seg as Part};
use super::hub::store::{node_of, value_of_json, with_tags, Entry};
use super::local::holds;
use super::message::Cause;
use super::op::{EditKind, Nodes};
use super::peer::{edit_value_of, Incoming, Peer, PeerOptions, Registration};
use super::wire::{self, Value};
use crate::error::{Error, Result};
use crate::node::Node;
use crate::path::Path;
use crate::yangdb::Edit;
use crate::Ydb;

/// The time before the next try, for a write that failed and for a datastore that is locked.
const AGAIN: Duration = Duration::from_millis(500);

type Pattern = Vec<Part>;

/// What the file tells about the hub and the owners.
#[derive(Default)]
struct Head {
    /// The run of the hub.
    run: String,
    /// The paths of the owners that gave their data one time or more, each with the time of
    /// the load that the hub had.
    owners: BTreeMap<String, u64>,
    /// The paths where the hub did not have the configuration of the file.
    differs: Vec<String>,
}

/// What became of an edit.
enum Put {
    Done,
    /// The datastore changed, or it is not free.
    Later(Duration),
    Refused(Error),
}

/// A peer that saves the configuration of one datastore in a file, and puts it back after
/// an owner loads its data and after the hub starts (docs/storage-peer-design.md).
///
/// Call [`Storage::serve`] again and again. The peer connects again after the connection is
/// lost.
pub struct Storage {
    peer: Peer,
    datastore: String,
    /// The kind of the nodes to read: a datastore without a schema has one kind.
    nodes: Nodes,
    file: PathBuf,
    _lock: File,
    /// `None`: there is no file yet, and the hub did not tell its run.
    head: Option<Head>,
    /// The configuration that the hub must have.
    wanted: Ydb,
    /// The configuration that the hub has.
    held: Ydb,
    /// The loads that the hub told on this connection.
    loads: BTreeMap<String, u64>,
    /// The paths of each owner registration that loaded.
    owners: Vec<Vec<String>>,
    /// The hub sent all of its content.
    synced: bool,
    /// The start of the datastore is complete.
    ready: bool,
    /// When to compare the two trees.
    compare: Option<Instant>,
    /// When to write the file.
    write: Option<Instant>,
    /// The text of the file.
    written: String,
    told: Vec<String>,
}

fn bad(m: String) -> Error {
    Error::InvalidValue(m)
}

/// `value` without the tag of a container with presence, which an edit does not have.
fn plain_presence(value: Value) -> Value {
    match value {
        Value::Tagged(tag, v) if tag == PRESENCE_TAG => plain_presence(*v),
        Value::Tagged(tag, v) => Value::Tagged(tag, Box::new(plain_presence(*v))),
        Value::Map(m) => {
            let m = m.into_iter().map(|(k, v)| (k, plain_presence(v)));
            Value::Map(m.collect())
        }
        Value::List(l) => Value::List(l.into_iter().map(plain_presence).collect()),
        Value::Scalar(_) => value,
    }
}

/// The value of `node` with the tags of its lists.
fn value_of(node: &Node) -> Value {
    with_tags(node, &value_of_json(&node.to_json()))
}

fn root_of(tree: &Ydb) -> Value {
    match tree.root().is_empty() {
        true => Value::Map(Vec::new()),
        false => value_of(tree.root()),
    }
}

/// Take the node at `at` away and put `value` there, or merge it.
fn change(tree: &mut Ydb, at: &[String], remove: bool, value: Option<&Value>) -> Result<()> {
    let text = to_string(at);
    match (remove, at) {
        (true, []) => tree.clear(),
        (true, _) => drop(tree.remove(&text)?),
        _ => {}
    }
    match value {
        Some(v) => tree.put(&text, node_of(v)).map(drop),
        None => Ok(()),
    }
}

/// The entries that make the tree `old` into `new`.
fn between(old: &Ydb, new: &Ydb) -> Vec<Entry> {
    let (mut entries, mut written) = (Vec::new(), Vec::new());
    let both = (&root_of(old), &root_of(new));
    differing(&Path::root(), &[], both, &mut entries, &mut written);
    entries.extend(written);
    entries
}

fn patterns(paths: &[String]) -> Vec<Pattern> {
    paths.iter().filter_map(|p| parse_pattern(p).ok()).collect()
}

/// The nodes below `node` that `pattern` matches.
fn matched(node: &Node, at: &Path, pattern: &[Part], found: &mut Vec<Path>) {
    let levels = path::levels_of(at);
    if holds(pattern, &levels) {
        return found.push(at.clone());
    }
    if relevant(pattern, &levels) {
        for (seg, child) in node.entries() {
            matched(child, &at.join(seg), pattern, found);
        }
    }
}

impl Head {
    fn text(&self, datastore: &str) -> String {
        let entry = |k: &str, v: Value| (k.to_owned(), v);
        let owner = |(path, time): (&String, &u64)| {
            Value::Map(vec![
                entry("path", Value::scalar(path)),
                entry("loaded_ms", Value::scalar(time)),
            ])
        };
        wire::emit(&Value::Map(vec![
            entry("datastore", Value::scalar(datastore)),
            entry("run", Value::scalar(&self.run)),
            entry(
                "owners",
                Value::List(self.owners.iter().map(owner).collect()),
            ),
            entry(
                "differs",
                Value::List(self.differs.iter().map(Value::scalar).collect()),
            ),
        ]))
    }

    /// Read the text of [`Head::text`]. `None`: a member is not there, or is wrong.
    fn read(v: &Value) -> Option<Head> {
        let list = |name: &str| match v.get(name) {
            Some(l) => l.as_list(),
            None => Some(&[][..]),
        };
        let owner = |o: &Value| {
            let path = o.get("path")?.as_str()?;
            parse_pattern(path).ok()?;
            Some((path.to_owned(), o.get("loaded_ms")?.as_str()?.parse().ok()?))
        };
        let path = |p: &Value| parse_path(p.as_str()?).ok().map(|p| to_string(&p));
        Some(Head {
            run: v.get("run")?.as_str()?.to_owned(),
            owners: list("owners")?.iter().map(owner).collect::<Option<_>>()?,
            differs: list("differs")?.iter().map(path).collect::<Option<_>>()?,
        })
    }
}

/// The two documents of a file.
fn parsed(text: &str, datastore: &str) -> std::result::Result<(Head, Ydb), String> {
    let (head, body) = text
        .split_once("\n---\n")
        .ok_or("two documents are needed")?;
    // the directives of the second document follow the end of the first one
    let head = head.split_once("\n...").map_or(head, |(h, _)| h);
    let limits = wire::Limits::frame(usize::MAX);
    let head = wire::parse(head, &limits).map_err(|e| e.to_string())?;
    match head.get("datastore").and_then(Value::as_str) {
        Some(d) if d == datastore => {}
        Some(d) => return Err(format!("it has the datastore `{d}`, not `{datastore}`")),
        None => return Err("`datastore` is missing".into()),
    }
    let head = Head::read(&head).ok_or("the first document is wrong")?;
    let value = edit_value_of(body).map_err(|e| e.to_string())?;
    if !matches!(value, Value::Map(_)) {
        return Err("the configuration is not a mapping".into());
    }
    let mut tree = Ydb::new(datastore);
    change(&mut tree, &[], false, Some(&value)).map_err(|e| e.to_string())?;
    Ok((head, tree))
}

/// `file` with `end` after its name.
fn beside(file: &FilePath, end: &str) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(end);
    PathBuf::from(name)
}

/// Put `text` in the place of `file`: after a failure, the file is the old one or the new
/// one.
fn replace(file: &FilePath, text: &str) -> io::Result<()> {
    let new = beside(file, ".new");
    let mut f = File::create(&new)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&new, file)?;
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty());
    File::open(dir.unwrap_or(FilePath::new(".")))?.sync_all()
}

impl Storage {
    /// Connect to the hub at `addr` as the peer of `options`, and read `file`, which has the
    /// configuration of `datastore`. The file can be missing. It is an error if the file is
    /// not valid or if another storage peer uses it.
    pub fn open(
        addr: &str,
        options: PeerOptions,
        datastore: &str,
        file: impl Into<PathBuf>,
    ) -> Result<Storage> {
        let file = file.into();
        let fault = |m: String| bad(format!("`{}`: {m}", file.display()));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(beside(&file, ".lock"))
            .map_err(|e| fault(format!("cannot open the lock: {e}")))?;
        // SAFETY: the file descriptor is open for as long as `lock` lives.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            let e = io::Error::last_os_error();
            return Err(fault(format!("the file is in use: {e}")));
        }
        let (head, wanted, written) = match std::fs::read_to_string(&file) {
            Ok(text) => {
                let (head, tree) = parsed(&text, datastore).map_err(fault)?;
                (Some(head), tree, text)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                (None, Ydb::new(datastore), String::new())
            }
            Err(e) => return Err(fault(e.to_string())),
        };
        let options = PeerOptions {
            reconnect: true,
            ..options
        };
        let mut peer = Peer::connect(addr, options)?;
        let mut all = peer.datastores().iter();
        let schema = all.any(|d| d.name == datastore && d.schema.is_some());
        let registration = Registration {
            local: false,
            loads: true,
            config_only: true,
            tags: true,
            ..Registration::subscriber()
        };
        peer.register(datastore, "/**", registration)?;
        Ok(Storage {
            peer,
            datastore: datastore.to_owned(),
            nodes: if schema { Nodes::Config } else { Nodes::All },
            file,
            _lock: lock,
            head,
            wanted,
            held: Ydb::new(datastore),
            loads: BTreeMap::new(),
            owners: Vec::new(),
            synced: false,
            ready: false,
            compare: None,
            write: None,
            written,
            told: Vec::new(),
        })
    }

    /// Wait for a message of the hub, at most `timeout`, and do what it needs. The result
    /// is what a person must know, for example a part of the configuration that an owner
    /// refused. An error is final.
    pub fn serve(&mut self, timeout: Duration) -> Result<Vec<String>> {
        let now = Instant::now();
        let next = [self.compare, self.write].into_iter().flatten().min();
        let wait = next.map_or(timeout, |t| t.saturating_duration_since(now).min(timeout));
        self.receive(wait)?;
        if self.ready && self.compare.is_some_and(|t| t <= Instant::now()) {
            self.compare = None;
            self.restore()?;
        }
        if self.ready && self.write.is_some_and(|t| t <= Instant::now()) {
            self.save();
        }
        Ok(std::mem::take(&mut self.told))
    }

    /// Take the messages that are there, for one second at most.
    fn receive(&mut self, mut wait: Duration) -> Result<()> {
        let end = Instant::now() + Duration::from_secs(1);
        loop {
            let events = self.peer.poll(wait)?;
            let more = !events.is_empty() && Instant::now() < end;
            for i in events {
                self.take(i)?;
            }
            if !more {
                return Ok(());
            }
            wait = Duration::ZERO;
        }
    }

    fn take(&mut self, i: Incoming) -> Result<()> {
        let now = Instant::now();
        match i {
            Incoming::Change {
                path, yaml, cause, ..
            } => {
                let at = parse_path(&path).map_err(Error::Protocol)?;
                let limits = wire::Limits::frame(usize::MAX).with_owner_tags();
                let value = yaml.map(|y| wire::parse(&y, &limits)).transpose();
                let value = value.map_err(|e| Error::Protocol(e.to_string()))?;
                let value = value.map(plain_presence);
                let remove = value.is_none();
                change(&mut self.held, &at, remove, value.as_ref())?;
                if self.synced && cause == Cause::Request {
                    change(&mut self.wanted, &at, remove, value.as_ref())?;
                    self.write.get_or_insert(now);
                }
            }
            Incoming::Synced { .. } => self.synced = true,
            Incoming::OwnerLoaded { paths, time_ms, .. } => self.loaded(paths, time_ms)?,
            Incoming::Ready { run, missing, .. } => {
                for m in missing {
                    let path = m.path.map(|p| format!(" of `{p}`")).unwrap_or_default();
                    self.told
                        .push(format!("the hub starts without `{}`{path}", m.name));
                }
                self.start(run)?;
            }
            Incoming::Lost => {
                if let (true, Some(head)) = (self.ready, &mut self.head) {
                    let entries = between(&self.held, &self.wanted);
                    head.differs = entries.iter().map(|e| to_string(&e.1)).collect();
                }
                self.held.clear();
                self.loads.clear();
                self.owners.clear();
                (self.synced, self.ready) = (false, false);
            }
            Incoming::RestoreFailed { failures } => {
                let first = failures.into_iter().next();
                let (code, message) = first.map(|f| (f.code, f.message)).unwrap_or_default();
                return Err(Error::Remote {
                    code,
                    message,
                    detail: None,
                });
            }
            Incoming::Error { code, message } => self.told.push(format!("{code}: {message}")),
            _ => {}
        }
        Ok(())
    }

    /// An owner gave its data. The configuration takes the values of an owner that the file
    /// does not know, where it has none.
    fn loaded(&mut self, paths: Vec<String>, time_ms: u64) -> Result<()> {
        // without a file, the configuration of the hub is the wanted one at the start
        let known = |p: &String| match &self.head {
            Some(h) => h.owners.contains_key(p),
            None => true,
        };
        let new: Vec<String> = paths.iter().filter(|p| !known(p)).cloned().collect();
        for pattern in patterns(&new) {
            let mut nodes = Vec::new();
            matched(self.held.root(), &Path::root(), &pattern, &mut nodes);
            for at in nodes {
                self.adopt(&at)?;
            }
        }
        if let Some(head) = &mut self.head {
            // the load of a known owner goes into the file after the start
            let known = |p: &&String| self.ready || new.contains(p);
            let known = paths.iter().filter(known).cloned();
            head.owners.extend(known.map(|p| (p, time_ms)));
        }
        self.loads
            .extend(paths.iter().map(|p| (p.clone(), time_ms)));
        if !self.owners.contains(&paths) {
            self.owners.push(paths);
        }
        let now = Instant::now();
        self.compare = Some(now);
        self.write.get_or_insert(now);
        Ok(())
    }

    /// Give the configuration what the hub has at `at` and below it, where it has nothing.
    fn adopt(&mut self, at: &Path) -> Result<()> {
        let node = |tree: &Ydb| match at.segments() {
            [] => Some(root_of(tree)),
            _ => tree.root().at_path(at).map(value_of),
        };
        let Some(has) = node(&self.held) else {
            return Ok(());
        };
        let levels = path::levels_of(at);
        let Some(mine) = node(&self.wanted) else {
            return change(&mut self.wanted, &levels, false, Some(&has));
        };
        let (mut removed, mut written) = (Vec::new(), Vec::new());
        differing(at, &levels, (&mine, &has), &mut removed, &mut written);
        for (kind, levels, value) in written {
            let at = Path::parse(&to_string(&levels))?;
            if kind == EditKind::Merge && self.wanted.root().at_path(&at).is_none() {
                change(&mut self.wanted, &levels, false, value.as_ref())?;
            }
        }
        Ok(())
    }

    /// The start of the datastore is complete. In the run of the file, the hub is right,
    /// but not at the paths of an owner that is away or that loaded again, and not where the
    /// hub did not have the configuration.
    fn start(&mut self, run: String) -> Result<()> {
        let keep = match &self.head {
            None => Some(Vec::new()),
            Some(h) if h.run == run => {
                let again = |(p, t): &(&String, &u64)| self.loads.get(*p) != Some(*t);
                let again = h.owners.iter().filter(again).map(|(p, _)| p.clone());
                Some(again.chain(h.differs.iter().cloned()).collect())
            }
            Some(_) => None,
        };
        if let Some(keep) = keep {
            let keep = patterns(&keep);
            for (kind, at, value) in between(&self.wanted, &self.held) {
                if !keep.iter().any(|p| relevant(p, &at)) {
                    let remove = kind != EditKind::Merge;
                    change(&mut self.wanted, &at, remove, value.as_ref())?;
                }
            }
        }
        let head = self.head.get_or_insert_with(Head::default);
        head.run = run;
        let loads = self.loads.iter().map(|(p, t)| (p.clone(), *t));
        head.owners.extend(loads);
        self.ready = true;
        let now = Instant::now();
        (self.compare, self.write) = (Some(now), Some(now));
        Ok(())
    }

    /// Make the configuration of the hub the wanted one: with one edit, or if the hub
    /// refuses it, with one edit for each owner and one for the rest.
    fn restore(&mut self) -> Result<()> {
        let whole = match self.put(|_| true)? {
            Put::Done => return Ok(()),
            Put::Later(wait) => return self.later(wait),
            Put::Refused(e) => e,
        };
        let mut parts: Vec<Vec<Pattern>> = self.owners.iter().map(|o| patterns(o)).collect();
        // the owners that are away
        let known = self.head.iter().flat_map(|h| h.owners.keys());
        let away = known.filter(|p| !self.loads.contains_key(*p));
        parts.extend(away.map(|p| patterns(std::slice::from_ref(p))));
        let part_of = |e: &Entry| {
            let has = |part: &Vec<Pattern>| part.iter().any(|p| holds(p, &e.1));
            parts.iter().position(has).unwrap_or(parts.len())
        };
        let entries = between(&self.held, &self.wanted);
        let mut open: Vec<usize> = entries.iter().map(part_of).collect();
        open.sort_unstable();
        open.dedup();
        let mut refused = vec![(open.first().copied().unwrap_or_default(), whole)];
        // a part can need another one, so the refused parts get one more try after a
        // part went in
        let mut more = open.len() > 1;
        while more {
            let mut again = Vec::new();
            for &n in &open {
                match self.put(|e| part_of(e) == n)? {
                    Put::Done => {}
                    Put::Later(wait) => return self.later(wait),
                    Put::Refused(e) => again.push((n, e)),
                }
            }
            more = !again.is_empty() && again.len() < open.len();
            open = again.iter().map(|r| r.0).collect();
            refused = again;
        }
        let entries = between(&self.held, &self.wanted);
        for (n, e) in refused {
            let at = entries.iter().filter(|e| part_of(e) == n);
            let at: Vec<String> = at.map(|e| format!("`{}`", to_string(&e.1))).collect();
            let m = format!("the hub does not take the saved {}: {e}", at.join(", "));
            self.told.push(m);
        }
        Ok(())
    }

    fn later(&mut self, wait: Duration) -> Result<()> {
        self.compare = Some(Instant::now() + wait);
        Ok(())
    }

    /// Send the differences that `part` has as one edit, if the datastore does not change
    /// before the edit.
    fn put(&mut self, part: impl Fn(&Entry) -> bool) -> Result<Put> {
        let entries = |s: &Storage| -> Vec<Entry> {
            let all = between(&s.held, &s.wanted).into_iter();
            all.filter(|e| part(e)).collect()
        };
        let Some((_, first, _)) = entries(self).into_iter().next() else {
            return Ok(Put::Done);
        };
        // the answer has the version of the datastore, and each change before it is here
        let at = to_string(&first);
        let read = self.peer.get_nodes(&self.datastore, &at, self.nodes, None);
        let version = match read {
            Ok(c) => c.version,
            Err(_) => return Ok(Put::Later(AGAIN)),
        };
        self.receive(Duration::ZERO)?;
        if !self.ready {
            return Ok(Put::Later(Duration::ZERO));
        }
        let edit = |(kind, at, value): Entry| {
            let (at, yaml) = (to_string(&at), value.as_ref().map(wire::emit));
            match (kind, yaml) {
                (EditKind::Merge, Some(y)) => Edit::merge(&at, &y),
                (_, Some(y)) => Edit::replace(&at, &y),
                (_, None) => Edit::remove(&at),
            }
        };
        let edits: Vec<Edit> = entries(self).into_iter().map(edit).collect();
        if edits.is_empty() {
            return Ok(Put::Done);
        }
        let done = self.peer.edit_if(&self.datastore, &version, &edits, false);
        // the changes of this edit come before its answer
        self.receive(Duration::ZERO)?;
        Ok(match done {
            Ok(()) => Put::Done,
            Err(Error::Timeout | Error::NotConnected(_)) => Put::Later(AGAIN),
            Err(e) => match e.code() {
                "version_mismatch" => Put::Later(Duration::ZERO),
                "busy" | "in_use" | "lock_denied" | "queue_full" | "not_ready" => Put::Later(AGAIN),
                _ => Put::Refused(e),
            },
        })
    }

    /// Write the file, if its text changed.
    fn save(&mut self) {
        self.write = None;
        let entries = between(&self.held, &self.wanted);
        let Some(head) = &mut self.head else {
            return;
        };
        head.differs = entries.iter().map(|e| to_string(&e.1)).collect();
        let body = wire::emit(&root_of(&self.wanted));
        // the text of a value with tags has the start of its document
        let start = if body.starts_with('%') { "" } else { "---\n" };
        let text = format!("{}...\n{start}{body}", head.text(&self.datastore));
        if text == self.written {
            return;
        }
        match replace(&self.file, &text) {
            Ok(()) => self.written = text,
            Err(e) => {
                self.write = Some(Instant::now() + AGAIN);
                let m = format!("cannot write `{}`: {e}", self.file.display());
                self.told.push(m);
            }
        }
    }
}
