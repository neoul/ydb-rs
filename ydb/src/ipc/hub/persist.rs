//! The files of a saved datastore (docs/persist-design.md): a snapshot, a log with one record
//! for each change, and a lock.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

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

pub(super) struct Saved {
    dir: PathBuf,
    pub(super) log: File,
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
            log,
            _lock: lock,
            number,
            log_len: complete as u64,
            snapshot_len,
            log_limit: LOG_LIMIT,
            broken: false,
        };
        Ok((saved, Loaded { snapshot, lines }))
    }

    /// Add one line and put it on the disk.
    pub(super) fn append(&mut self, records: &[Record]) -> io::Result<()> {
        if self.broken {
            return Err(io::Error::other("an earlier write of the log failed"));
        }
        let text = record_text(self.number + 1, records);
        let done = self
            .log
            .write_all(text.as_bytes())
            .and_then(|()| self.log.sync_data());
        match done {
            Ok(()) => {
                self.number += 1;
                self.log_len += text.len() as u64;
                Ok(())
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
        let tmp = self.dir.join("snapshot.tmp");
        let mut f = File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, self.dir.join("snapshot.yaml"))?;
        sync_dir(&self.dir)?;
        self.snapshot_len = text.len() as u64;
        self.log.set_len(0)?;
        self.log.sync_all()?;
        self.log_len = 0;
        Ok(())
    }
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
