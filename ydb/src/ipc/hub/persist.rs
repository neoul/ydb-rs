//! The files of a saved datastore (docs/persist-design.md): a snapshot, a log with one record
//! for each change, and a lock.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use crate::ipc::wire::{emit, parse, Limits, Value};

/// A snapshot is written when the log is larger than this and than the last snapshot.
const LOG_LIMIT: u64 = 1 << 20;

/// The first line of a snapshot: the number of the last change that it holds.
const NUMBER: &str = "# last change: ";

/// One change of the saved data: a delete (`value` is `None`) or a write.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Record {
    pub path: String,
    pub value: Option<Value>,
}

pub(crate) struct Saved {
    dir: PathBuf,
    pub(super) log: Arc<File>,
    /// With this, another thread writes the files (docs/hub-threads-design.md).
    later: Option<Later>,
    /// Held as long as the datastore uses the directory.
    _lock: File,
    /// The number of the last line.
    number: u64,
    log_len: u64,
    snapshot_len: u64,
    pub(super) log_limit: u64,
    /// A write failed, so the state of the log is not sure.
    pub(super) broken: bool,
}

/// What the files hold.
pub(super) struct Loaded {
    /// The YAML of the tree in the snapshot, if there is one.
    pub snapshot: Option<String>,
    /// The lines after the snapshot, in their order.
    pub lines: Vec<Vec<Record>>,
}

/// The end of one record of the log (the YAML document end marker).
const END: &str = "\n...\n";

/// The files are written by the hub itself, so a large datastore must fit.
fn limits() -> Limits {
    Limits {
        bytes: usize::MAX,
        depth: 1000,
        nodes: usize::MAX,
        // an edit can have the tag of a list
        tags: true,
        presence: false,
    }
}

fn entry(k: &str, v: Value) -> (String, Value) {
    (k.to_owned(), v)
}

/// One record: a YAML document and its end marker.
fn record_text(number: u64, records: &[Record]) -> String {
    let changes = records
        .iter()
        .map(|r| {
            let mut m = vec![entry("path", Value::Scalar(r.path.clone()))];
            if let Some(v) = &r.value {
                m.push(entry("value", v.clone()));
            }
            Value::Map(m)
        })
        .collect();
    let doc = Value::Map(vec![
        entry("n", Value::scalar(number)),
        entry("changes", Value::List(changes)),
    ]);
    format!("{}{END}", emit(&doc).trim_end())
}

fn number_of(v: &Value) -> Option<u64> {
    v.get("n")?.as_str()?.parse().ok()
}

fn read_record(text: &str) -> Option<(u64, Vec<Record>)> {
    let v = parse(text, &limits()).ok()?;
    let records = v
        .get("changes")?
        .as_list()?
        .iter()
        .map(|c| {
            Some(Record {
                path: c.get("path")?.as_str()?.to_owned(),
                value: c.get("value").cloned(),
            })
        })
        .collect::<Option<_>>()?;
    Some((number_of(&v)?, records))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

fn read_text(file: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

impl Saved {
    /// Take the directory and read what it holds. An incomplete last line of the log is
    /// cut off: its change got no reply.
    pub(super) fn open(dir: &Path) -> Result<(Saved, Loaded), String> {
        let fail = |what: &str, e: io::Error| format!("`{}`: {what}: {e}", dir.display());
        std::fs::create_dir_all(dir).map_err(|e| fail("cannot make the directory", e))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))
            .map_err(|e| fail("cannot open the lock", e))?;
        // SAFETY: the file descriptor is open for as long as `lock` lives.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(fail("the directory is in use", io::Error::last_os_error()));
        }

        let (mut number, mut snapshot, mut snapshot_len) = (0, None, 0);
        let file = dir.join("snapshot.yaml");
        if let Some(text) = read_text(&file).map_err(|e| fail("cannot read the snapshot", e))? {
            number = text
                .lines()
                .next()
                .and_then(|l| l.strip_prefix(NUMBER))
                .and_then(|n| n.parse().ok())
                .ok_or_else(|| format!("`{}` is not a snapshot", file.display()))?;
            snapshot_len = text.len() as u64;
            snapshot = Some(text);
        }

        let file = dir.join("log");
        let text = read_text(&file)
            .map_err(|e| fail("cannot read the log", e))?
            .unwrap_or_default();
        let complete = text.rfind(END).map_or(0, |i| i + END.len());
        let mut lines = Vec::new();
        for (i, doc) in text[..complete].split_terminator(END).enumerate() {
            let (n, records) = read_record(doc)
                .ok_or_else(|| format!("`{}`: record {} is bad", file.display(), i + 1))?;
            // a record that the snapshot holds stays when the hub stopped before it emptied
            // the log
            if n > number {
                number = n;
                lines.push(records);
            }
        }
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file)
            .map_err(|e| fail("cannot open the log", e))?;
        log.set_len(complete as u64)
            .and_then(|()| log.sync_all())
            .and_then(|()| sync_dir(dir))
            .map_err(|e| fail("cannot prepare the log", e))?;
        let saved = Saved {
            dir: dir.to_owned(),
            log: Arc::new(log),
            later: None,
            _lock: lock,
            number,
            log_len: complete as u64,
            snapshot_len,
            log_limit: LOG_LIMIT,
            broken: false,
        };
        Ok((saved, Loaded { snapshot, lines }))
    }

    /// The directory of the files.
    pub(super) fn dir(&self) -> &Path {
        &self.dir
    }

    /// From now on, the thread that reads the jobs of `later` writes the files.
    pub(super) fn save_later(&mut self, later: Later) {
        self.later = Some(later);
    }

    /// Add one line and put it on the disk. With another thread for the files, give it the
    /// line: the line is not on the disk yet. The result is then the ticket of the line, if
    /// the hub waits for it.
    pub(super) fn append(&mut self, records: &[Record]) -> io::Result<Option<u64>> {
        if self.broken {
            return Err(io::Error::other("an earlier write of the log failed"));
        }
        let text = record_text(self.number + 1, records);
        if let Some(later) = &self.later {
            let ticket = later.tickets.fetch_add(1, Ordering::SeqCst) + 1;
            let len = text.len() as u64;
            let job = Job::Append {
                ticket,
                name: later.name.clone(),
                log: self.log.clone(),
                text,
            };
            if later.jobs.send(job).is_err() {
                self.broken = true;
                return Err(io::Error::other("the thread that saves is not there"));
            }
            self.number += 1;
            self.log_len += len;
            // without the wait, nobody needs the ticket
            return Ok(later.wait.then_some(ticket));
        }
        let mut log = &*self.log;
        let done = log
            .write_all(text.as_bytes())
            .and_then(|()| self.log.sync_data());
        match done {
            Ok(()) => {
                self.number += 1;
                self.log_len += text.len() as u64;
                Ok(None)
            }
            Err(e) => {
                self.broken = true;
                // best effort: the line got no reply
                let _ = self.log.set_len(self.log_len);
                Err(e)
            }
        }
    }

    /// Is it time for a new snapshot?
    pub(super) fn wants_snapshot(&self) -> bool {
        !self.broken && self.log_len > self.log_limit.max(self.snapshot_len)
    }

    /// Write the whole tree (its YAML dump, with the `!ydb!` tags) and empty the log.
    pub(super) fn snapshot(&mut self, tree: &str) -> io::Result<()> {
        // a comment, so that the file is the YAML of the tree
        let text = format!("{NUMBER}{}\n{tree}", self.number);
        let len = text.len() as u64;
        match &self.later {
            // the lines that wait come before the snapshot, and it holds them
            Some(later) => {
                let job = Job::Snapshot {
                    name: later.name.clone(),
                    dir: self.dir.clone(),
                    log: self.log.clone(),
                    text,
                };
                later
                    .jobs
                    .send(job)
                    .map_err(|_| io::Error::other("the thread that saves is not there"))?;
            }
            None => write_snapshot(&self.dir, &self.log, &text)?,
        }
        self.snapshot_len = len;
        self.log_len = 0;
        Ok(())
    }
}

/// Write the snapshot file and empty the log.
fn write_snapshot(dir: &Path, log: &File, text: &str) -> io::Result<()> {
    let tmp = dir.join("snapshot.tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, dir.join("snapshot.yaml"))?;
    sync_dir(dir)?;
    log.set_len(0)?;
    log.sync_all()
}

/// What a saved datastore needs to give its writes to the thread that saves.
#[derive(Clone)]
pub(crate) struct Later {
    pub jobs: Sender<Job>,
    /// The last ticket that the hub gave. A ticket is the number of a line that waits.
    pub tickets: Arc<AtomicU64>,
    /// The name of the datastore.
    pub name: Arc<str>,
    /// The hub holds its messages until the line is on the disk.
    pub wait: bool,
}

/// One write for the thread that saves.
pub(crate) enum Job {
    /// Add `text` to the log.
    Append {
        ticket: u64,
        name: Arc<str>,
        log: Arc<File>,
        text: String,
    },
    /// Write the snapshot `text` and empty the log.
    Snapshot {
        name: Arc<str>,
        dir: PathBuf,
        log: Arc<File>,
        text: String,
    },
}

/// The result of one [`Job::Append`].
#[derive(Debug)]
pub(crate) struct Written {
    pub ticket: u64,
    pub name: Arc<str>,
    pub error: Option<String>,
}

/// The log of one datastore in one batch.
struct Batch {
    name: Arc<str>,
    log: Arc<File>,
    /// The length that the log goes back to if a write fails.
    start: u64,
    /// The places in the results of the lines that are written and not on the disk.
    lines: Vec<usize>,
    error: Option<String>,
}

/// Do `jobs` in their order, with one `fdatasync` for each log. The results have the order
/// of the lines. `broken` has the datastores with a write that failed: they get no more
/// writes.
pub(crate) fn write_batch(broken: &mut HashSet<Arc<str>>, jobs: Vec<Job>) -> Vec<Written> {
    let mut results: Vec<Written> = Vec::new();
    let mut batches: Vec<Batch> = Vec::new();
    fn batch<'a>(all: &'a mut Vec<Batch>, name: &Arc<str>, log: &Arc<File>) -> &'a mut Batch {
        let at = match all.iter().position(|b| b.name == *name) {
            Some(at) => at,
            None => {
                let (start, error) = match log.metadata() {
                    Ok(m) => (m.len(), None),
                    Err(e) => (0, Some(e.to_string())),
                };
                all.push(Batch {
                    name: name.clone(),
                    log: log.clone(),
                    start,
                    lines: Vec::new(),
                    error,
                });
                all.len() - 1
            }
        };
        &mut all[at]
    }
    for job in jobs {
        match job {
            Job::Append {
                ticket,
                name,
                log,
                text,
            } => {
                let was_broken = broken.contains(&name);
                results.push(Written {
                    ticket,
                    name: name.clone(),
                    error: was_broken.then(|| "an earlier write of the log failed".to_owned()),
                });
                if was_broken {
                    continue;
                }
                let b = batch(&mut batches, &name, &log);
                b.lines.push(results.len() - 1);
                if b.error.is_none() {
                    b.error = (&*log)
                        .write_all(text.as_bytes())
                        .err()
                        .map(|e| e.to_string());
                }
            }
            Job::Snapshot {
                name,
                dir,
                log,
                text,
            } => {
                if broken.contains(&name) {
                    continue;
                }
                let b = batch(&mut batches, &name, &log);
                if b.error.is_some() {
                    continue;
                }
                match write_snapshot(&dir, &log, &text) {
                    // the snapshot has the lines before it
                    Ok(()) => {
                        b.lines.clear();
                        b.start = 0;
                    }
                    Err(e) => log::warn!("ydb hub: cannot write a snapshot: {e}"),
                }
            }
        }
    }
    for mut b in batches {
        if b.error.is_none() && !b.lines.is_empty() {
            b.error = b.log.sync_data().err().map(|e| e.to_string());
        }
        let Some(error) = b.error else { continue };
        // best effort: the lines got no reply
        let _ = b.log.set_len(b.start);
        broken.insert(b.name);
        for at in b.lines {
            results[at].error = Some(error.clone());
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_keeps_its_text_and_the_order_of_its_keys() {
        let v = Value::Map(vec![
            entry("b", Value::scalar("007")),
            entry(
                "a",
                Value::List(vec![Value::scalar(""), Value::Map(vec![])]),
            ),
            entry("...", Value::scalar("two\nlines\n...\n")),
        ]);
        let r = [
            Record {
                path: "/x".into(),
                value: Some(v),
            },
            Record {
                path: "/y".into(),
                value: None,
            },
        ];
        let text = record_text(7, &r);
        // the marker is only at the end
        assert_eq!(text.matches(END).count(), 1, "{text}");
        let (n, back) = read_record(text.strip_suffix(END).unwrap()).unwrap();
        assert_eq!((n, back.as_slice()), (7, &r[..]));
        assert_eq!(read_record("n: 1"), None);
        assert_eq!(read_record("changes: []"), None);
        assert_eq!(read_record("nonsense: ["), None);
    }
}
