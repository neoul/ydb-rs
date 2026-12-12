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
    s.files().log = std::fs::File::open(d.0.join("log")).unwrap();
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
    s.save_removal(&p("/a"), &[(p("/a/y"), v("2"))]);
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
