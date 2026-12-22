//! A hub that saves on another thread (docs/hub-threads-design.md). The tests do the work
//! of that thread themselves, so each step is at a known moment.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver};

use super::*;
use crate::ipc::hub::persist::{write_batch, Job};
use crate::ipc::hub::schemas::SaveSpec;

/// A hub with the saved datastore `main`, and the records that wait for the disk.
struct Later {
    s: Sim,
    jobs: Receiver<Job>,
    broken: std::collections::HashSet<Arc<str>>,
    dir: PathBuf,
}

fn dir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::SeqCst);
    let d = std::env::temp_dir().join(format!("ydb-later-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

impl Later {
    fn new() -> Later {
        Later::open(dir())
    }

    fn open(dir: PathBuf) -> Later {
        Later::open_with(dir, true)
    }

    /// With `wait`, the hub holds its messages until the records are on the disk.
    fn open_with(dir: PathBuf, wait: bool) -> Later {
        let mut schemas = Schemas::default();
        let spec = SaveSpec {
            dir: Some(dir.clone()),
            ..SaveSpec::default()
        };
        schemas.save.insert("main".into(), spec);
        let cfg = Sim::new().hub.cfg.clone();
        let mut s = Sim::new();
        s.hub = Hub::with_schemas(cfg, &schemas).unwrap();
        let (tx, jobs) = channel();
        s.hub.save_later(tx, wait);
        Later {
            s,
            jobs,
            broken: Default::default(),
            dir,
        }
    }

    /// Do the work of the thread: put the records that wait on the disk, and tell the hub.
    fn write_out(&mut self) {
        let jobs: Vec<Job> = self.jobs.try_iter().collect();
        let results = write_batch(&mut self.broken, jobs);
        let outs = self.s.hub.saved(&results, self.s.now);
        self.s.absorb(outs);
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }

    /// From now on, no record goes into the log.
    fn break_log(&mut self) {
        let file = std::fs::File::open(self.dir.join("log")).unwrap();
        self.s.hub.stores.get_mut("main").unwrap().files().log = Arc::new(file);
    }

    /// A provider with the owner registration of `/a`.
    fn owner(&mut self) -> u64 {
        let (p, _) = self.s.provider("p");
        self.s.add_owner(p, 1, "/a", 0, OnLost::Stale);
        self.s.ack_ok(p, 1);
        p
    }
}

impl Drop for Later {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn an_edit_gets_its_reply_when_its_record_is_on_the_disk() {
    let mut l = Later::new();
    let p = l.owner();
    l.s.write(p, Some(5), "/a/x", "1");
    l.s.none(p);
    assert!(!l.log().contains("/a/x"), "{}", l.log());
    l.write_out();
    assert!(l.log().contains("/a/x"), "{}", l.log());
    l.s.ack_ok(p, 5);
    // and the next hub has it
    let dir = std::mem::replace(&mut l.dir, dir());
    drop(l);
    let mut l = Later::open(dir);
    let (ui, _) = l.s.consumer("ui");
    assert_eq!(content_of(&mut l.s, ui, "/a"), Some(v("x: 1")));
}

#[test]
fn a_subscriber_hears_of_a_change_when_it_is_on_the_disk() {
    let mut l = Later::new();
    let p = l.owner();
    let (ui, _) = l.s.consumer("ui");
    l.s.subscribe(ui, 3, "/**");
    while l
        .s
        .inbox
        .get_mut(&ui)
        .is_some_and(|q| q.pop_front().is_some())
    {}
    l.s.write(p, Some(5), "/a/x", "1");
    l.s.none(ui);
    l.write_out();
    match l.s.take(ui) {
        Message::Notify {
            notice: Notice::Change { path, .. },
            ..
        } => assert_eq!(path, "/a/x"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_reply_of_get_waits_for_the_records_before_it() {
    let mut l = Later::new();
    let p = l.owner();
    let (ui, _) = l.s.consumer("ui");
    l.s.write(p, Some(5), "/a/x", "1");
    get(&mut l.s, ui, 7, "main", "/a");
    // the reply has data that is not on the disk
    l.s.none(ui);
    l.write_out();
    assert_eq!(content(&mut l.s, ui).0, Some(v("x: 1")));
}

#[test]
fn a_message_goes_at_once_when_no_record_waits() {
    let mut l = Later::new();
    let p = l.owner();
    let (ui, _) = l.s.consumer("ui");
    assert_eq!(content_of(&mut l.s, ui, "/a"), None);
    l.s.write(p, Some(5), "/a/x", "1");
    l.write_out();
    l.s.ack_ok(p, 5);
    assert_eq!(content_of(&mut l.s, ui, "/a"), Some(v("x: 1")));
}

#[test]
fn the_messages_of_a_connection_keep_their_order() {
    let mut l = Later::new();
    let p = l.owner();
    l.s.write(p, Some(5), "/a/x", "1");
    get(&mut l.s, p, 6, "main", "/a/x");
    l.s.write(p, Some(7), "/a/x", "2");
    l.write_out();
    l.s.ack_ok(p, 5);
    assert_eq!(content(&mut l.s, p).0, Some(v("1")));
    l.s.ack_ok(p, 7);
}

#[test]
fn a_write_that_fails_gives_the_error_to_each_edit_that_waits() {
    let mut l = Later::new();
    let p = l.owner();
    l.s.write(p, Some(4), "/a/x", "1");
    l.write_out();
    l.s.ack_ok(p, 4);
    let (ui, _) = l.s.consumer("ui");
    l.s.subscribe(ui, 3, "/**");
    while l
        .s
        .inbox
        .get_mut(&ui)
        .is_some_and(|q| q.pop_front().is_some())
    {}
    l.break_log();
    l.s.write(p, Some(5), "/a/x", "2");
    l.s.write(p, Some(6), "/a/y", "3");
    l.write_out();
    assert_eq!(l.s.ack_err(p, 5), Code::StorageFailed);
    assert_eq!(l.s.ack_err(p, 6), Code::StorageFailed);
    l.s.none(p);
    // nobody heard of the changes, and the tree is that of the disk
    l.s.none(ui);
    assert!(l.s.closed.is_empty(), "{:?}", l.s.closed);
    let (q, _) = l.s.consumer("q");
    assert_eq!(content_of(&mut l.s, q, "/a"), Some(v("x: 1")));
    // the datastore takes no more edits
    l.s.write(p, Some(8), "/a/x", "4");
    assert_eq!(l.s.ack_err(p, 8), Code::StorageFailed);
}

#[test]
fn a_write_that_fails_closes_a_connection_that_waits_for_other_data() {
    let mut l = Later::new();
    let p = l.owner();
    let (ui, _) = l.s.consumer("ui");
    l.break_log();
    l.s.write(p, Some(5), "/a/x", "2");
    // this reply has the data of the edit that fails
    get(&mut l.s, ui, 7, "main", "/a");
    l.write_out();
    assert_eq!(l.s.ack_err(p, 5), Code::StorageFailed);
    l.s.none(ui);
    assert_eq!(l.s.closed, vec![ui]);
}

#[test]
fn a_hub_that_saves_at_once_holds_no_message() {
    let d = dir();
    let mut l = Later::open(d);
    // the same datastore, without the thread
    let dir2 = dir();
    let mut schemas = Schemas::default();
    let spec = SaveSpec {
        dir: Some(dir2.clone()),
        ..SaveSpec::default()
    };
    schemas.save.insert("main".into(), spec);
    l.s.hub = Hub::with_schemas(l.s.hub.cfg.clone(), &schemas).unwrap();
    let p = l.owner();
    l.s.write(p, Some(5), "/a/x", "1");
    l.s.ack_ok(p, 5);
    let _ = std::fs::remove_dir_all(dir2);
}

#[test]
fn without_the_wait_an_edit_gets_its_reply_before_the_disk() {
    let mut l = Later::open_with(dir(), false);
    let p = l.owner();
    let (ui, _) = l.s.consumer("ui");
    l.s.write(p, Some(5), "/a/x", "1");
    l.s.ack_ok(p, 5);
    assert!(!l.log().contains("/a/x"), "{}", l.log());
    assert_eq!(content_of(&mut l.s, ui, "/a"), Some(v("x: 1")));
    l.write_out();
    assert!(l.log().contains("/a/x"), "{}", l.log());
    l.s.none(p);
}

#[test]
fn without_the_wait_a_write_that_fails_stops_the_datastore() {
    let mut l = Later::open_with(dir(), false);
    let p = l.owner();
    let (ui, _) = l.s.consumer("ui");
    l.break_log();
    l.s.write(p, Some(5), "/a/x", "1");
    l.s.ack_ok(p, 5);
    l.write_out();
    // the peers heard of the edit, so the hub does not take it back
    l.s.none(p);
    assert!(l.s.closed.is_empty(), "{:?}", l.s.closed);
    assert_eq!(content_of(&mut l.s, ui, "/a"), Some(v("x: 1")));
    l.s.write(p, Some(6), "/a/x", "2");
    assert_eq!(l.s.ack_err(p, 6), Code::StorageFailed);
}
