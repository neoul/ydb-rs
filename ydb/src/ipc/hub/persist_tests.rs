//! Saved datastores (docs/persist-design.md).

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use super::path::{parse_path, to_string};
use super::store::{Backend, EditError, Entry, TreeStore};
use crate::ipc::op::EditKind;
use crate::ipc::wire::{parse, Value};
use crate::schema::SchemaSet;

/// A directory that is removed at the end of the test.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static N: AtomicUsize = AtomicUsize::new(0);
        let n = N.fetch_add(1, Ordering::SeqCst);
        let d = std::env::temp_dir().join(format!("ydb-persist-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn file(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const MODULE: &str = "module p { namespace urn:p; prefix p;
  container sys { leaf name { type string; } leaf uptime { config false; type uint32; } }
  container ports { list port { key name; leaf name { type string; }
    leaf mtu { type uint32; } container state { config false; leaf rx { type uint32; } } } } }";

fn schema() -> Arc<SchemaSet> {
    let d = Dir::new();
    let file = d.0.join("p.yang");
    std::fs::write(&file, MODULE).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&file).unwrap();
    Arc::new(s)
}

fn p(s: &str) -> Vec<String> {
    parse_path(s).unwrap()
}

fn v(s: &str) -> Value {
    parse(s, &Default::default()).unwrap()
}

fn merge(path: &str, yaml: &str) -> Entry {
    (EditKind::Merge, p(path), Some(v(yaml)))
}

fn of(kind: EditKind, path: &str, yaml: Option<&str>) -> Entry {
    (kind, p(path), yaml.map(v))
}

fn open(d: &Dir, with_schema: bool, config_only: bool, stale: bool) -> TreeStore {
    let mut s = if with_schema {
        TreeStore::checked("s", schema(), false)
    } else {
        TreeStore::new("s")
    };
    s.open_saved(&d.0, config_only, stale).unwrap();
    s
}

fn yaml(s: &TreeStore) -> String {
    s.tree().to_yaml()
}

fn marks(s: &TreeStore) -> Vec<String> {
    s.stale_marks(&[]).iter().map(|m| to_string(m)).collect()
}

#[test]
fn the_data_is_there_after_a_restart() {
    for with_schema in [false, true] {
        let d = Dir::new();
        let mut s = open(&d, with_schema, false, false);
        s.edit(&[
            merge("/sys/name", "\"007\""),
            merge("/ports/port[name=b]/mtu", "2"),
        ])
        .unwrap();
        s.edit(&[
            merge("/ports/port[name=a]/mtu", "1"),
            merge("/ports/port[name=c]/mtu", "3"),
        ])
        .unwrap();
        s.edit(&[of(EditKind::Delete, "/ports/port[name=c]", None)])
            .unwrap();
        s.edit(&[of(EditKind::Replace, "/sys", Some("{name: r1}"))])
            .unwrap();
        let before = yaml(&s);
        drop(s);
        // twice: the first start replays the log, the second reads the snapshot
        for start in 0..2 {
            let now = yaml(&open(&d, with_schema, false, false));
            assert_eq!(now, before, "schema {with_schema}, start {start}");
        }
        assert_eq!(d.file("log"), "");
    }
}

#[test]
fn a_refused_edit_is_not_saved() {
    let d = Dir::new();
    let mut s = open(&d, true, false, false);
    s.edit(&[merge("/sys/name", "a")]).unwrap();
    let before = d.file("log");
    assert!(s
        .edit(&[merge("/sys/name", "b"), merge("/none", "1")])
        .is_err());
    assert_eq!(d.file("log"), before);
}

#[test]
fn a_large_log_becomes_a_snapshot() {
    let d = Dir::new();
    let mut s = open(&d, false, false, false);
    s.files().log_limit = 0;
    s.edit(&[merge("/a", "1")]).unwrap();
    assert_eq!(d.file("log"), "");
    assert!(
        d.file("snapshot.yaml").contains("# last change: 1"),
        "{}",
        d.file("snapshot.yaml")
    );
    drop(s);
    assert!(yaml(&open(&d, false, false, false)).contains("a: 1"));
}

#[test]
fn a_line_that_the_snapshot_holds_is_not_applied_again() {
    let d = Dir::new();
    let mut s = open(&d, false, false, false);
    s.edit(&[merge("/l", "[x]")]).unwrap();
    s.edit(&[of(EditKind::Delete, "/l[0]", None), merge("/k", "1")])
        .unwrap();
    let log = d.file("log");
    let before = yaml(&s);
    drop(s);
    drop(open(&d, false, false, false));
    // as after a crash between the snapshot and the empty log
    std::fs::write(d.0.join("log"), log).unwrap();
    assert_eq!(yaml(&open(&d, false, false, false)), before);
}

#[test]
fn an_incomplete_last_line_is_cut_off_and_a_bad_line_stops_the_start() {
    let d = Dir::new();
    let mut s = open(&d, false, false, false);
    s.edit(&[merge("/a", "1")]).unwrap();
    drop(s);
    let good = d.file("log");
    std::fs::write(d.0.join("log"), format!("{good}n: 2\nchanges:\n")).unwrap();
    assert!(yaml(&open(&d, false, false, false)).contains("a: 1"));
    let d2 = Dir::new();
    std::fs::write(d2.0.join("log"), format!("nonsense\n...\n{good}")).unwrap();
    assert!(TreeStore::new("s").open_saved(&d2.0, false, false).is_err());
    std::fs::write(d2.0.join("log"), "").unwrap();
    std::fs::write(d2.0.join("snapshot.yaml"), "a: 1").unwrap();
    assert!(TreeStore::new("s").open_saved(&d2.0, false, false).is_err());
}

#[test]
fn saved_data_with_a_name_that_no_path_can_have_stops_the_start() {
    let d = Dir::new();
    let mut s = open(&d, false, false, false);
    s.edit(&[merge("/a", "{bob: 1}")]).unwrap();
    drop(s);
    let good = d.file("log");
    assert!(good.contains("bob"));
    std::fs::write(d.0.join("log"), good.replace("bob", "'bob '")).unwrap();
    let e = TreeStore::new("s").open_saved(&d.0, false, false);
    assert!(e.unwrap_err().contains("bob "));
}

#[test]
fn a_directory_has_one_user_and_the_schema_must_accept_the_data() {
    let d = Dir::new();
    let mut s = open(&d, false, false, false);
    assert!(TreeStore::new("t").open_saved(&d.0, false, false).is_err());
    s.edit(&[merge("/unknown", "1")]).unwrap();
    drop(s);
    let mut with_schema = TreeStore::checked("s", schema(), false);
    assert!(with_schema.open_saved(&d.0, false, false).is_err());
}

#[test]
fn config_saves_no_state() {
    let d = Dir::new();
    let mut s = open(&d, true, true, false);
    s.edit(&[merge("/sys", "{name: r1, uptime: 5}")]).unwrap();
    s.edit(&[merge("/ports/port", "[{name: a, mtu: 1, state: {rx: 7}}]")])
        .unwrap();
    let saved = d.file("log");
    assert!(
        !saved.contains("uptime") && !saved.contains("rx"),
        "{saved}"
    );
    // a change of state alone does not touch the disk
    for state in [
        merge("/sys/uptime", "6"),
        merge("/ports/port[name=a]/state/rx", "8"),
        merge("/ports/port[name=a]/state", "{rx: 9}"),
        of(EditKind::Delete, "/sys/uptime", None),
    ] {
        s.edit(&[state]).unwrap();
        assert_eq!(d.file("log"), saved);
    }
    drop(s);
    let back = yaml(&open(&d, true, true, false));
    assert!(
        back.contains("mtu: 1") && back.contains("name: r1"),
        "{back}"
    );
    assert!(!back.contains("rx") && !back.contains("uptime"), "{back}");
}

#[test]
fn loaded_data_can_be_marked_stale_and_a_write_takes_its_part_out() {
    for with_schema in [false, true] {
        let d = Dir::new();
        let mut s = open(&d, with_schema, false, false);
        s.edit(&[
            merge("/sys/name", "r1"),
            merge("/ports/port[name=a]/mtu", "1"),
        ])
        .unwrap();
        s.edit(&[merge("/ports/port[name=b]/mtu", "2")]).unwrap();
        drop(s);
        assert_eq!(marks(&open(&d, with_schema, false, false)), [""; 0]);
        let mut s = open(&d, with_schema, false, true);
        assert_eq!(marks(&s), ["/"]);
        s.edit(&[merge("/ports/port[name=a]/mtu", "9")]).unwrap();
        let left = marks(&s);
        if with_schema {
            assert_eq!(
                left,
                ["/ports/port[name=a]/name", "/ports/port[name=b]", "/sys"]
            );
        } else {
            assert!(
                left.contains(&"/sys".to_owned()) && !left.contains(&"/".to_owned()),
                "{left:?}"
            );
        }
        assert!(!s.is_stale(&p("/ports/port[name=a]/mtu")));
        s.edit(&[merge("/", "{sys: {name: r2}}")]).unwrap();
        assert_eq!(marks(&s), [""; 0]);
    }
}

#[test]
fn a_failed_write_takes_the_edit_back_and_stops_the_datastore() {
    let d = Dir::new();
    let mut s = open(&d, false, false, false);
    s.edit(&[merge("/a", "1")]).unwrap();
    let before = yaml(&s);
    // a file that cannot be written
    s.files().log = Arc::new(std::fs::File::open(d.0.join("log")).unwrap());
    for _ in 0..2 {
        let r = s.edit(&[merge("/a", "2")]);
        assert!(matches!(r, Err(EditError::Storage(_))), "{r:?}");
        assert_eq!(yaml(&s), before);
    }
}

/// `on_lost: remove` is not an edit, and it is saved too.
#[test]
fn a_removal_is_saved() {
    let d = Dir::new();
    let mut s = open(&d, false, false, false);
    s.edit(&[merge("/a", "{x: 1, y: 2}")]).unwrap();
    s.delete(&p("/a")).unwrap();
    s.put(&p("/a/y"), &v("2")).unwrap();
    s.save_removal(&p("/a"), &[(p("/a/y"), v("2"))], None);
    let before = yaml(&s);
    drop(s);
    assert_eq!(yaml(&open(&d, false, false, false)), before);
}

/// The time of one change of a saved datastore. Run with
/// `cargo test --release -p ydb --lib measure_persist_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn measure_persist_cost() {
    for n in [100usize, 10_000, 100_000] {
        let d = Dir::new();
        let mut s = open(&d, false, false, false);
        // in parts: the test reads each value with the limits of a wire message
        for part in (0..n).collect::<Vec<_>>().chunks(5_000) {
            let items: Vec<String> = part
                .iter()
                .map(|i| format!("p{i}: {{speed: 1, state: up}}"))
                .collect();
            s.edit(&[merge("/ports", &format!("{{{}}}", items.join(", ")))])
                .unwrap();
        }
        let t = std::time::Instant::now();
        for _ in 0..20 {
            s.edit(&[merge("/ports/p1/speed", "2")]).unwrap();
        }
        let change = t.elapsed() / 20;
        let t = std::time::Instant::now();
        let tree = s.tree().to_yaml();
        s.files().snapshot(&tree).unwrap();
        let snapshot = t.elapsed();
        drop(s);
        let t = std::time::Instant::now();
        drop(open(&d, false, false, false));
        println!(
            "{n:>7} entries: change {change:?}, snapshot {snapshot:?}, start {:?}",
            t.elapsed()
        );
    }
}

const MIXED: &str = "module q { namespace urn:q; prefix q;
  container c {
    leaf uplink { type leafref { path '/c/port/name'; } }
    leaf uptime { config false; type uint32; }
    list port { key name; leaf name { type string; } leaf mtu { type uint32; }
      leaf rx { config false; type uint32; } }
    list rule { key id; ordered-by user; leaf id { type string; } leaf act { type string; }
      leaf hits { config false; type uint32; } } } }";

fn mixed() -> Arc<SchemaSet> {
    let d = Dir::new();
    let file = d.0.join("q.yang");
    std::fs::write(&file, MIXED).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&file).unwrap();
    Arc::new(s)
}

/// A `full` datastore that saves configuration only; `snapshot` writes one after each edit.
fn config_store(d: &Dir, snapshot: bool) -> TreeStore {
    let mut s = TreeStore::checked("s", mixed(), true);
    s.open_saved(&d.0, true, false).unwrap();
    if snapshot {
        s.files().log_limit = 0;
    }
    s
}

/// What a restart gives does not depend on whether the data is in the log or in a snapshot,
/// and it is the configuration part of the tree before the restart.
#[test]
fn the_log_and_the_snapshot_give_the_same_configuration() {
    let steps: Vec<Vec<Entry>> = vec![
        // state creates an entry, then the configuration refers to it
        vec![merge("/c/port[name=eth0]/rx", "7")],
        vec![merge("/c/uplink", "eth0")],
        vec![merge("/c/port", "[{name: eth1, rx: 1}]")],
        vec![merge(
            "/c",
            "{uptime: 3, port: [{name: eth2, mtu: 9, rx: 2}]}",
        )],
        vec![of(
            EditKind::Replace,
            "/c/port[name=eth2]",
            Some("{name: eth2, rx: 4}"),
        )],
        vec![merge("/c/rule", "[{id: b, act: x}, {id: a, act: y}]")],
        vec![merge("/c/rule[id=b]/hits", "1")],
        vec![merge("/c/rule", "[{id: b, act: z, hits: 2}]")],
        vec![merge("/c/rule[id=new]/hits", "1")],
        vec![
            merge("/c/port[name=eth3]/rx", "1"),
            of(EditKind::Delete, "/c/port[name=eth1]", None),
        ],
        vec![merge("/", "{c: {uptime: 1, port: [{name: eth4, rx: 1}]}}")],
        vec![merge(
            "/c/port",
            "[{name: \"a]b/c'd\", rx: 1}, {name: eth0, mtu: 3}]",
        )],
    ];
    for upto in 1..=steps.len() {
        let results: Vec<String> = [false, true]
            .into_iter()
            .map(|snapshot| {
                let d = Dir::new();
                let mut s = config_store(&d, snapshot);
                for edit in &steps[..upto] {
                    s.edit(edit).unwrap_or_else(|e| panic!("{edit:?}: {e:?}"));
                }
                drop(s);
                yaml(&config_store(&d, false))
            })
            .collect();
        assert_eq!(results[0], results[1], "after step {upto}");
        assert!(!results[0].contains("rx") && !results[0].contains("hits"));
    }
    let d = Dir::new();
    let mut s = config_store(&d, false);
    for edit in &steps {
        s.edit(edit).unwrap();
    }
    drop(s);
    let back = yaml(&config_store(&d, false));
    for name in ["eth0", "eth2", "eth3", "eth4", "a]b/c", "uplink: eth0"] {
        assert!(back.contains(name), "{name}: {back}");
    }
    assert!(!back.contains("eth1") && back.contains("mtu: 3"), "{back}");
    // the order of a list that the user orders
    let (b, a, new) = (back.find("id: b"), back.find("id: a"), back.find("id: new"));
    assert!(b < a && a < new && b.is_some(), "{back}");
}

#[test]
fn state_that_creates_nothing_does_not_touch_the_disk() {
    let d = Dir::new();
    let mut s = config_store(&d, false);
    s.edit(&[merge("/c/port", "[{name: eth0, rx: 1}]")])
        .unwrap();
    s.edit(&[merge("/c/rule[id=a]/act", "x")]).unwrap();
    let saved = d.file("log");
    assert!(saved.contains("eth0"), "{saved}");
    for state in [
        merge("/c/port", "[{name: eth0, rx: 2}]"),
        merge("/c/port[name=eth0]/rx", "3"),
        merge("/c", "{uptime: 5}"),
        merge("/c/uptime", "6"),
        merge("/c/rule[id=a]/hits", "9"),
        of(EditKind::Delete, "/c/port[name=eth0]/rx", None),
    ] {
        s.edit(std::slice::from_ref(&state))
            .unwrap_or_else(|e| panic!("{state:?}: {e:?}"));
        assert_eq!(d.file("log"), saved, "{state:?}");
    }
}

#[test]
fn a_removal_of_configuration_and_state_is_saved() {
    let d = Dir::new();
    let mut s = config_store(&d, false);
    s.edit(&[merge(
        "/c/port",
        "[{name: a, mtu: 1, rx: 1}, {name: b, mtu: 2}]",
    )])
    .unwrap();
    let port = p("/c/port[name=a]");
    s.delete(&port).unwrap();
    s.save_removal(&port, &[], None);
    drop(s);
    let back = yaml(&config_store(&d, false));
    assert!(
        back.contains("name: b") && !back.contains("name: a"),
        "{back}"
    );
}

#[test]
#[ignore = "a measurement, not a check"]
fn measure_state_write_cost() {
    for n in [100usize, 10_000] {
        let d = Dir::new();
        let mut s = TreeStore::checked("s", mixed(), false);
        s.open_saved(&d.0, true, false).unwrap();
        for part in (0..n).collect::<Vec<_>>().chunks(2_000) {
            let items: Vec<String> = part
                .iter()
                .map(|i| format!("{{name: p{i}, mtu: 1}}"))
                .collect();
            s.edit(&[merge("/c/port", &format!("[{}]", items.join(", ")))])
                .unwrap();
        }
        for (what, path, value) in [
            ("leaf", "/c/port[name=p1]/rx", "2"),
            ("entry in the list", "/c/port", "[{name: p1, rx: 2}]"),
        ] {
            let t = std::time::Instant::now();
            for _ in 0..20 {
                s.edit(&[merge(path, value)]).unwrap();
            }
            println!(
                "{n:>6} entries: state write of a {what} {:?}",
                t.elapsed() / 20
            );
        }
    }
}

mod thread {
    //! The work of the thread that saves (docs/hub-threads-design.md).
    use std::collections::HashSet;
    use std::fs::{File, OpenOptions};
    use std::sync::Arc;

    use super::super::persist::{write_batch, Job};
    use super::Dir;

    fn log(d: &Dir) -> Arc<File> {
        let f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(d.0.join("log"));
        Arc::new(f.unwrap())
    }

    fn append(ticket: u64, name: &str, log: &Arc<File>, text: &str) -> Job {
        Job::Append {
            ticket,
            name: name.into(),
            log: log.clone(),
            text: text.into(),
        }
    }

    #[test]
    fn the_records_of_a_batch_go_into_their_logs() {
        let (a, b) = (Dir::new(), Dir::new());
        let (la, lb) = (log(&a), log(&b));
        let jobs = vec![
            append(1, "a", &la, "one\n"),
            append(2, "b", &lb, "two\n"),
            append(3, "a", &la, "three\n"),
        ];
        let r = write_batch(&mut HashSet::new(), jobs);
        let got: Vec<_> = r.iter().map(|r| (r.ticket, r.error.is_none())).collect();
        assert_eq!(got, [(1, true), (2, true), (3, true)]);
        assert_eq!(&*r[1].name, "b");
        assert_eq!(a.file("log"), "one\nthree\n");
        assert_eq!(b.file("log"), "two\n");
    }

    #[test]
    fn a_log_that_fails_fails_each_record_of_its_datastore() {
        let (a, b) = (Dir::new(), Dir::new());
        let (la, lb) = (log(&a), log(&b));
        let mut broken = HashSet::new();
        write_batch(&mut broken, vec![append(1, "a", &la, "one\n")]);
        // a file that cannot be written
        let bad = Arc::new(File::open(a.0.join("log")).unwrap());
        let jobs = vec![
            append(2, "a", &la, "two\n"),
            append(3, "a", &bad, "three\n"),
            append(4, "b", &lb, "four\n"),
        ];
        let r = write_batch(&mut broken, jobs);
        let got: Vec<_> = r.iter().map(|r| (r.ticket, r.error.is_none())).collect();
        assert_eq!(got, [(2, false), (3, false), (4, true)]);
        // the log has only what got "ok"
        assert_eq!(a.file("log"), "one\n");
        assert_eq!(b.file("log"), "four\n");
        // and the datastore stays broken
        let r = write_batch(&mut broken, vec![append(5, "a", &la, "five\n")]);
        assert!(r[0].error.is_some());
        assert_eq!(a.file("log"), "one\n");
    }

    #[test]
    fn a_snapshot_of_a_batch_empties_the_log() {
        let a = Dir::new();
        let la = log(&a);
        let snapshot = Job::Snapshot {
            name: "a".into(),
            dir: a.0.clone(),
            log: la.clone(),
            text: "# last change: 1\nx: 1\n".into(),
        };
        let jobs = vec![
            append(1, "a", &la, "one\n"),
            snapshot,
            append(2, "a", &la, "two\n"),
        ];
        let r = write_batch(&mut HashSet::new(), jobs);
        assert!(r.iter().all(|r| r.error.is_none()));
        assert_eq!(a.file("snapshot.yaml"), "# last change: 1\nx: 1\n");
        assert_eq!(a.file("log"), "two\n");
    }
}
