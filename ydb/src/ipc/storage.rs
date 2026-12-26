//! A peer that saves the configuration of a datastore (docs/storage-peer-design.md).
//!
//! It keeps two trees: the wanted configuration, which the file has, and the configuration
//! of the hub. A change of a peer goes into both. A load goes into the second one only, and
//! then one edit makes it the same as the first one.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt};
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
use crate::node::{Kind, Node};
use crate::path::Path;
use crate::yang::{list_keys, Schema};
use crate::yangdb::Edit;
use crate::Ydb;

/// The time before the next try, for a write that failed and for a datastore that is locked.
const AGAIN: Duration = Duration::from_millis(500);

type Pattern = Vec<Part>;

/// A change of the hub: the place, the new value, and why. `None`: the node goes away.
type Changed = (Vec<String>, Option<Value>, Cause);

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
    addr: String,
    options: PeerOptions,
    /// When to connect with a new peer, because the hub did not answer the registration.
    connect: Option<Instant>,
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
    /// The messages of a change that is not complete.
    parts: Vec<Changed>,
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
    /// The next text of the file.
    unwritten: Option<String>,
    /// The file is larger than one message of the hub.
    large: bool,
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

/// What a node must have in common with another one for a merge: its kind, and the keys of a
/// list. The order of a list is not a part of it.
fn shape(node: &Node) -> (Kind, Option<Vec<String>>) {
    let kind = match node.kind() {
        Kind::OMap => Kind::Map,
        kind => kind,
    };
    (kind, list_keys(node).map(|(_, keys, _)| keys))
}

/// If a merge at `node` has a meaning only with all of `node`: a sequence has positions, and no
/// names. The names in a leaf-list are its values.
fn one_node(node: &Node) -> bool {
    let leaf_list = matches!(node.schema(), Some(Schema::LeafList { .. }));
    node.kind() == Kind::Seq && !leaf_list
}

/// The nodes of `new` that the wanted configuration gets from the hub, the highest ones.
fn to_copy(new: &Node, wanted: Option<&Node>, held: &Node, at: &Path, found: &mut Vec<Path>) {
    for (seg, new) in new.entries() {
        let at = at.join(seg.clone());
        let Some(h) = held.child(&seg) else {
            continue;
        };
        match wanted.and_then(|w| w.child(&seg)) {
            _ if one_node(h) => found.push(at),
            // the change has the order that a user gives, and the file does not know it
            Some(w) if new.kind() == Kind::OMap && w.kind() != h.kind() => found.push(at),
            Some(w) if shape(w) != shape(h) => found.push(at),
            w => to_copy(new, w, h, &at, found),
        }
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

/// If the same request can work later.
fn temporary(e: &Error) -> bool {
    let codes = ["busy", "in_use", "lock_denied", "queue_full", "not_ready"];
    matches!(e, Error::Timeout | Error::NotConnected(_)) || codes.contains(&e.code())
}

/// Put `text` in the place of `file`: after a failure, the file is the old one or the new
/// one. The configuration can have secrets, so only the user of the program reads a new file.
/// A file that was there keeps its owner and its mode.
fn replace(file: &FilePath, text: &str) -> io::Result<()> {
    let new = beside(file, ".new");
    // a file that is left from an earlier write has its own mode
    if let Err(e) = std::fs::remove_file(&new) {
        if e.kind() != io::ErrorKind::NotFound {
            return Err(e);
        }
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&new)?;
    if let Ok(old) = std::fs::metadata(file) {
        let has = f.metadata()?;
        let same = (has.uid(), has.gid()) == (old.uid(), old.gid());
        // without the right to give the file away, it stays private
        if same || fchown(&f, Some(old.uid()), Some(old.gid())).is_ok() {
            f.set_permissions(old.permissions())?;
        }
    }
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&new, file)?;
    let dir = file.parent().filter(|d| !d.as_os_str().is_empty());
    File::open(dir.unwrap_or(FilePath::new(".")))?.sync_all()
}

/// A peer with the registration of a storage peer of `datastore`.
fn connect_and_register(addr: &str, options: &PeerOptions, datastore: &str) -> Result<Peer> {
    let mut peer = Peer::connect(addr, options.clone())?;
    let registration = Registration {
        local: false,
        loads: true,
        config_only: true,
        tags: true,
        ..Registration::subscriber()
    };
    peer.register(datastore, "/**", registration)?;
    Ok(peer)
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
        let peer = connect_and_register(addr, &options, datastore)?;
        let mut all = peer.datastores().iter();
        let schema = all.any(|d| d.name == datastore && d.schema.is_some());
        Ok(Storage {
            peer,
            addr: addr.to_owned(),
            options,
            connect: None,
            datastore: datastore.to_owned(),
            nodes: if schema { Nodes::Config } else { Nodes::All },
            file,
            _lock: lock,
            head,
            wanted,
            held: Ydb::new(datastore),
            loads: BTreeMap::new(),
            owners: Vec::new(),
            parts: Vec::new(),
            synced: false,
            ready: false,
            compare: None,
            write: None,
            written,
            unwritten: None,
            large: false,
            told: Vec::new(),
        })
    }

    /// Wait for a message of the hub, at most `timeout`, and do what it needs. The result
    /// is what a person must know, for example a part of the configuration that an owner
    /// refused. An error is final.
    pub fn serve(&mut self, timeout: Duration) -> Result<Vec<String>> {
        let now = Instant::now();
        // before the start is complete, only a write that failed is work
        let compare = self.compare.filter(|_| self.ready);
        let write = self.write;
        let write = write.filter(|_| self.ready || self.unwritten.is_some());
        let next = [self.connect, compare, write].into_iter().flatten().min();
        let wait = next.map_or(timeout, |t| t.saturating_duration_since(now).min(timeout));
        match self.connect {
            None => self.receive(wait)?,
            Some(_) => {
                std::thread::sleep(wait);
                self.connect_again()?;
            }
        }
        if self.ready && self.compare.is_some_and(|t| t <= Instant::now()) {
            self.compare = None;
            self.restore()?;
        }
        if self.write.is_some_and(|t| t <= Instant::now()) {
            match self.ready {
                true => self.save(),
                false => self.write_file(),
            }
        }
        Ok(std::mem::take(&mut self.told))
    }

    /// Make a new connection, if it is time.
    fn connect_again(&mut self) -> Result<()> {
        if self.connect.is_none_or(|t| t > Instant::now()) {
            return Ok(());
        }
        match connect_and_register(&self.addr, &self.options, &self.datastore) {
            Ok(peer) => (self.peer, self.connect) = (peer, None),
            Err(e) if temporary(&e) || matches!(e, Error::Io(_)) => {
                self.connect = Some(Instant::now() + AGAIN);
            }
            Err(e) => return Err(e),
        }
        Ok(())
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
        if self.connect.is_some() {
            // a message of the old connection
            return Ok(());
        }
        match i {
            Incoming::Change {
                path,
                yaml,
                cause,
                more,
                ..
            } => {
                let at = parse_path(&path).map_err(Error::Protocol)?;
                let limits = wire::Limits::frame(usize::MAX).with_owner_tags();
                let value = yaml.map(|y| wire::parse(&y, &limits)).transpose();
                let value = value.map_err(|e| Error::Protocol(e.to_string()))?;
                self.parts.push((at, value.map(plain_presence), cause));
                if !more {
                    for part in std::mem::take(&mut self.parts) {
                        self.changed(part)?;
                    }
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
            Incoming::Lost => self.lost(),
            Incoming::RestoreFailed { failures } => {
                let first = failures.into_iter().next();
                let (code, message) = first.map(|f| (f.code, f.message)).unwrap_or_default();
                if code != "timeout" {
                    return Err(Error::Remote {
                        code,
                        message,
                        detail: None,
                    });
                }
                // the hub can have the registration, so a new connection makes it again
                self.lost();
                self.connect = Some(Instant::now());
            }
            Incoming::Error { code, message } => self.told.push(format!("{code}: {message}")),
            _ => {}
        }
        Ok(())
    }

    /// The hub changed its configuration.
    fn changed(&mut self, (at, value, cause): Changed) -> Result<()> {
        let remove = value.is_none();
        change(&mut self.held, &at, remove, value.as_ref())?;
        if self.synced && cause == Cause::Request {
            let at = Path::parse(&to_string(&at))?;
            if self.follow(&at, value.as_ref()).is_err() {
                self.copy(&at)?;
            }
            self.write.get_or_insert(Instant::now());
        }
        Ok(())
    }

    /// Make the change of `value` at `at` in the wanted configuration too. The two trees can
    /// differ, because the hub refused a value of the file or because a restore did not
    /// come yet. The hub sends no position, so the change goes by names and keys. Where that is
    /// not possible, the wanted configuration gets the node of the hub.
    fn follow(&mut self, at: &Path, value: Option<&Value>) -> Result<()> {
        let segments = at.segments();
        for len in 0..=segments.len() {
            let place = Path::from_segments(segments[..len].iter().cloned());
            let held = self.held.root().at_path(&place);
            let wanted = self.wanted.root().at_path(&place);
            let two = matches!((wanted, held), (Some(w), Some(h)) if shape(w) != shape(h));
            if two || held.is_some_and(one_node) {
                return self.copy(&place);
            }
        }
        let levels = path::levels_of(at);
        if value.is_none() {
            return change(&mut self.wanted, &levels, true, None);
        }
        let mut new = Ydb::new("");
        change(&mut new, &levels, false, value)?;
        let mut places = Vec::new();
        let (wanted, held) = (self.wanted.root(), self.held.root());
        to_copy(new.root(), Some(wanted), held, &Path::root(), &mut places);
        for place in &places {
            new.remove(&to_string(&path::levels_of(place)))?;
        }
        // from `at`, because the lists above it have no tag of their order in `new`
        let rest = match places.is_empty() {
            true => value.cloned(),
            false => new.root().at_path(at).map(value_of),
        };
        change(&mut self.wanted, &levels, false, rest.as_ref())?;
        places.iter().try_for_each(|place| self.copy(place))
    }

    /// Give the wanted configuration the node of the hub at `place`.
    fn copy(&mut self, place: &Path) -> Result<()> {
        let node = match place.segments() {
            [] => Some(root_of(&self.held)),
            _ => self.held.root().at_path(place).map(value_of),
        };
        let levels = path::levels_of(place);
        change(&mut self.wanted, &levels, true, node.as_ref())
    }

    /// The connection is lost. The next hub can be another one, so the file gets the changes
    /// that came before.
    fn lost(&mut self) {
        if self.ready {
            self.save();
        }
        self.held.clear();
        self.parts.clear();
        self.loads.clear();
        self.owners.clear();
        (self.synced, self.ready) = (false, false);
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
            Err(e) if temporary(&e) => return Ok(Put::Later(AGAIN)),
            Err(e) => return Ok(Put::Refused(e)),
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
            Err(e) if e.code() == "version_mismatch" => Put::Later(Duration::ZERO),
            Err(e) if temporary(&e) => Put::Later(AGAIN),
            Err(e) => Put::Refused(e),
        })
    }

    /// Write the file, if its text changed.
    fn save(&mut self) {
        let entries = between(&self.held, &self.wanted);
        let Some(head) = &mut self.head else {
            return;
        };
        head.differs = entries.iter().map(|e| to_string(&e.1)).collect();
        let body = wire::emit(&root_of(&self.wanted));
        // the text of a value with tags has the start of its document
        let start = if body.starts_with('%') { "" } else { "---\n" };
        let text = format!("{}...\n{start}{body}", head.text(&self.datastore));
        self.unwritten = Some(text);
        self.write_file();
    }

    /// Write the next text of the file. After a failure, it stays the next one.
    fn write_file(&mut self) {
        let Some(text) = self.unwritten.take() else {
            return;
        };
        self.write = None;
        if text == self.written {
            return;
        }
        match replace(&self.file, &text) {
            Ok(()) => {
                let (size, most) = (text.len(), self.peer.max_frame());
                if size > most && !self.large {
                    let file = self.file.display();
                    let m = format!(
                        "`{file}` has {size} bytes, and one message has {most} at the most: the \
                         hub can refuse it after a start. Make `max_frame` larger"
                    );
                    self.told.push(m);
                }
                self.large = size > most;
                self.written = text;
            }
            Err(e) => {
                self.unwritten = Some(text);
                self.write = Some(Instant::now() + AGAIN);
                let m = format!("cannot write `{}`: {e}", self.file.display());
                self.told.push(m);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::peer::RestoreFailure;
    use crate::{HubOptions, HubServer};

    /// A hub, a storage peer of `main` that is ready, and its file.
    fn ready(name: &str) -> (HubServer, Storage, PathBuf) {
        let name = format!("ydb-storage-unit-{name}-{}", std::process::id());
        let addr = format!("unix-abstract://{name}");
        let mut hub = HubServer::new(HubOptions::default()).unwrap();
        hub.listen(&addr).unwrap();
        let file = std::env::temp_dir().join(name);
        let of = file.clone();
        let opened = std::thread::spawn(move || {
            Storage::open(&addr, PeerOptions::new("store"), "main", of).unwrap()
        });
        while !opened.is_finished() {
            hub.run_once(Some(Duration::from_millis(1))).unwrap();
        }
        let mut s = opened.join().unwrap();
        until(&mut hub, &mut s, |s| s.ready);
        (hub, s, file)
    }

    fn until(hub: &mut HubServer, s: &mut Storage, done: impl Fn(&Storage) -> bool + Sync) {
        let end = Instant::now() + Duration::from_secs(10);
        std::thread::scope(|t| {
            let served = t.spawn(|| {
                while !done(s) {
                    assert!(Instant::now() < end);
                    s.serve(Duration::from_millis(5)).unwrap();
                }
            });
            while !served.is_finished() {
                hub.run_once(Some(Duration::from_millis(1))).unwrap();
            }
        });
    }

    fn change(path: &str, yaml: Option<&str>, more: bool) -> Incoming {
        Incoming::Change {
            reg: 1,
            path: path.into(),
            yaml: yaml.map(str::to_owned),
            more,
            cause: Cause::Request,
        }
    }

    fn remove(file: &FilePath) {
        for end in ["", ".lock"] {
            let _ = std::fs::remove_file(beside(file, end));
        }
    }

    #[test]
    fn a_change_that_is_not_complete_is_not_saved() {
        let (_hub, mut s, file) = ready("parts");
        s.take(change("/acl", Some("{a: 1}"), false)).unwrap();
        // the hub ends between the two messages of a `replace`
        s.take(change("/acl", None, true)).unwrap();
        s.take(Incoming::Lost).unwrap();
        assert!(std::fs::read_to_string(&file).unwrap().contains("a: 1"));
        s.take(Incoming::Synced { reg: 1 }).unwrap();
        s.take(change("/acl", None, true)).unwrap();
        s.take(change("/acl", Some("{b: 1}"), false)).unwrap();
        assert_eq!(wire::emit(&root_of(&s.wanted)).trim(), "acl:\n  b: 1");
        remove(&file);
    }

    fn tree(yaml: &str) -> Ydb {
        let mut tree = Ydb::new("main");
        let value = edit_value_of(yaml).unwrap();
        super::change(&mut tree, &[], false, Some(&value)).unwrap();
        tree
    }

    #[test]
    fn a_change_takes_only_the_nodes_of_another_shape_from_the_hub() {
        let (_hub, mut s, file) = ready("shape");
        for (wanted, held, path, yaml, result) in [
            // the saved value is a scalar
            (
                "{a: 5, o: 1}",
                "{a: {z: 1}}",
                "/a/x",
                "2",
                "{a: {x: 2, z: 1}, o: 1}",
            ),
            // the change is at the node itself, or above it
            (
                "{a: [1, 2], o: 1}",
                "{a: {z: 1}}",
                "/a",
                "{x: 2}",
                "{a: {x: 2, z: 1}, o: 1}",
            ),
            (
                "{a: [1, 2], o: 1}",
                "{a: {z: 1}}",
                "/",
                "{a: {x: 2}}",
                "{a: {x: 2, z: 1}, o: 1}",
            ),
            // the list has other keys now
            (
                "{a: !ydb!list:id [{id: 1}], o: 1}",
                "{a: !ydb!list:name [{name: p}]}",
                "/a",
                "!ydb!list:name [{name: q}]",
                "{a: !ydb!list:name [{name: p}, {name: q}], o: 1}",
            ),
            // a refused value that the change does not have stays
            (
                "{a: [1, 2], o: 1}",
                "{a: {z: 1}}",
                "/",
                "{b: 1}",
                "{a: [1, 2], b: 1, o: 1}",
            ),
            // a list with another order is the same list
            (
                "{a: !ydb!list:n [{n: p}, {n: q}]}",
                "{a: !ydb!user-list:n [{n: p}]}",
                "/a[n=p]/x",
                "1",
                "{a: !ydb!list:n [{n: p, x: 1}, {n: q}]}",
            ),
            // but the change has the order of the hub
            (
                "{a: !ydb!list:n [{n: p}, {n: z}]}",
                "{a: !ydb!user-list:n [{n: z}]}",
                "/a",
                "!ydb!user-list:n [{n: q}, {n: p}]",
                "{a: !ydb!user-list:n [{n: z}, {n: q}, {n: p}]}",
            ),
            // a number is the name of a member in a mapping
            (
                "{m: {0: a, 5: b}}",
                "{m: {0: a}}",
                "/m[0]",
                "c",
                "{m: {0: c, 5: b}}",
            ),
            // a sequence without keys is one node, and a change is not made two times
            ("{a: 5, o: 1}", "{a: [1]}", "/a", "[7]", "{a: [1, 7], o: 1}"),
            (
                "{a: [{b: 1}, {c: 2}], o: 1}",
                "{a: [1]}",
                "/a",
                "[7]",
                "{a: [1, 7], o: 1}",
            ),
            // also below a node that the file does not have
            (
                "{o: 1}",
                "{a: {s: [1], t: 1}}",
                "/a",
                "{s: [7]}",
                "{a: {s: [1, 7]}, o: 1}",
            ),
            // a leaf-list has its values as names
            (
                "{a: !ydb!leaf-list [x]}",
                "{a: !ydb!leaf-list [y]}",
                "/a",
                "!ydb!leaf-list [z]",
                "{a: !ydb!leaf-list [x, z]}",
            ),
            // the same shape: only the change
            (
                "{a: {x: 1, y: 1}}",
                "{a: {z: 1}}",
                "/a/x",
                "2",
                "{a: {x: 2, y: 1}}",
            ),
        ] {
            (s.wanted, s.held) = (tree(wanted), tree(held));
            let value = wire::emit(&edit_value_of(yaml).unwrap());
            s.take(change(path, Some(&value), false)).unwrap();
            assert_eq!(
                root_of(&s.wanted),
                root_of(&tree(result)),
                "{wanted} {path} {yaml}"
            );
        }
        // a removal
        (s.wanted, s.held) = (tree("{a: [1, 2], o: 1}"), tree("{a: {x: 1, z: 1}}"));
        s.take(change("/a/x", None, false)).unwrap();
        assert_eq!(root_of(&s.wanted), root_of(&tree("{a: {z: 1}, o: 1}")));
        remove(&file);
    }

    #[test]
    fn a_write_that_fails_at_the_end_of_the_hub_is_tried_again() {
        let (_hub, mut s, file) = ready("late-write");
        s.take(change("/a", Some("1"), false)).unwrap();
        // the temporary file cannot be made
        let block = beside(&file, ".new");
        std::fs::create_dir(&block).unwrap();
        s.take(Incoming::Lost).unwrap();
        std::fs::remove_dir(&block).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while !std::fs::read_to_string(&file).unwrap().contains("a: 1") {
            assert!(Instant::now() < end);
            s.serve(Duration::from_millis(20)).unwrap();
        }
        remove(&file);
    }

    #[test]
    fn a_registration_without_an_answer_in_time_is_made_again() {
        let (mut hub, mut s, file) = ready("late");
        let failed = |code: &str| Incoming::RestoreFailed {
            failures: vec![RestoreFailure {
                reg: 1,
                datastore: "main".into(),
                path: "/**".into(),
                code: code.into(),
                message: "no reply".into(),
            }],
        };
        s.take(Incoming::Lost).unwrap();
        s.take(failed("timeout")).unwrap();
        // the old connection can still have messages
        s.take(Incoming::Synced { reg: 1 }).unwrap();
        s.take(change("/late", Some("1"), false)).unwrap();
        assert!(!s.synced && s.held.root().is_empty());
        until(&mut hub, &mut s, |s| s.ready);
        // a refusal is final
        assert!(s.take(failed("bad_value")).is_err());
        remove(&file);
    }
}
