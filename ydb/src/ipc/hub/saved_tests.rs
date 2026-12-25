//! The saved configuration goes in after the owners gave their data
//! (docs/owner-load-design.md).

use super::txn::hub_saved;
use super::*;
use crate::ipc::op::DifferenceOp as Op;

/// A peer of [`Sim`] has a lease of 2 s, so the time is short.
const WAIT: u64 = 500;

/// A directory for the saved data of one test.
fn dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ydb-hub-saved-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn spec(dir: &std::path::Path, restore: &str) -> schemas::SaveSpec {
    schemas::SaveSpec {
        dir: Some(dir.to_owned()),
        restore: Some(restore.to_owned()),
        ..schemas::SaveSpec::default()
    }
}

/// A hub with `restore=after_load` for `running`, and the client `ui`.
fn start(dir: &std::path::Path) -> (Sim, u64) {
    let wait = |c: &mut HubConfig| c.restore_wait_ms = WAIT;
    let mut s = Sim::of(hub_saved(wait, Some(spec(dir, "after_load"))).unwrap());
    let (ui, _) = s.join("ui");
    (s, ui)
}

impl Sim {
    /// The owner `name` of `path` in `running` registers and gives `data`.
    fn gives(&mut self, name: &str, path: &str, data: &str) -> u64 {
        let (c, asked) = self.loader(name, "running", path);
        self.answer_with(c, &asked.0, asked.1, data);
        assert_eq!(self.loaded(c), (None, vec![]));
        c
    }

    /// `ui` changes `path` of `running`, and the owner `c` applies the change.
    fn changes(&mut self, ui: u64, id: u64, c: u64, path: &str, value: &str) {
        self.put(ui, id, "running", path, value);
        let apply = self.asked_to(c, "apply");
        self.says(c, &apply, Ok(()));
        self.ack_ok(ui, id);
    }
}

/// A directory with the saved configuration `sys: {name: r0, mtu: 9000}`. With `known`,
/// the list of the owners has `sysd` at `/sys`.
fn saved(name: &str, known: bool) -> std::path::PathBuf {
    let dir = dir(name);
    let (mut s, ui) = start(&dir);
    if known {
        let sysd = s.gives("sysd", "/sys", "sys: {name: r0, mtu: 1500}");
        s.advance(WAIT);
        s.none(sysd);
        s.changes(ui, 2, sysd, "/sys/mtu", "9000");
    } else {
        s.put(ui, 2, "running", "/sys", "{name: r0, mtu: 9000}");
        s.ack_ok(ui, 2);
    }
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("9000")));
    dir
}

#[test]
fn the_saved_configuration_goes_in_when_no_load_came_for_the_time() {
    let dir = saved("goes-in", false);
    let (mut s, ui) = start(&dir);
    // the datastore starts empty, and the saved copy has the configuration
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), None);
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("9000")));
    let sysd = s.gives("sysd", "/sys", "sys: {name: r0, mtu: 1500}");
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    // the saved copy does not follow a load
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("9000")));
    s.advance(WAIT - 1);
    s.none(sysd);
    s.advance(1);
    let apply = s.asked_to(sysd, "apply");
    let changed = (
        Op::Modified,
        "/d:sys/mtu".to_owned(),
        Some(v("1500")),
        Some(v("9000")),
    );
    assert_eq!(apply.entries(), [changed]);
    s.says(sysd, &apply, Ok(()));
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
    // no peer asked for the change
    s.none(ui);
    s.none(sysd);
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_refused_saved_configuration_stays_in_the_saved_copy() {
    let dir = saved("refused", false);
    let (mut s, ui) = start(&dir);
    let sysd = s.gives("sysd", "/sys", "sys: {name: r0, mtu: 1500}");
    s.advance(WAIT);
    let apply = s.asked_to(sysd, "apply");
    s.says(sysd, &apply, Err((Code::Invalid, "no")));
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("1500")));
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("9000")));
    // a change that succeeds goes into the saved copy
    s.changes(ui, 2, sysd, "/sys/mtu", "1400");
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("1400")));
    drop(s);
    // the next hub has the value of the change
    let (mut s, ui) = start(&dir);
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("1400")));
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn each_load_starts_the_time_again() {
    let dir = saved("again", false);
    let (mut s, _) = start(&dir);
    let sysd = s.gives("sysd", "/sys", "sys: {name: r0, mtu: 1500}");
    s.advance(WAIT - 100);
    s.gives("portd", "/ports", "");
    s.advance(100);
    s.none(sysd);
    s.advance(WAIT - 100);
    s.asked_to(sysd, "apply");
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_saved_copy_takes_the_configuration_of_a_new_owner() {
    let dir = saved("new-owner", false);
    let (mut s, ui) = start(&dir);
    let portd = s.gives("portd", "/ports", "ports: {port: [{name: e0}]}");
    s.advance(WAIT);
    // the saved copy had nothing at the path: the owner keeps its configuration
    s.none(portd);
    let name = "/ports/port[name=e0]/name";
    assert_eq!(s.now_at(ui, "running", name), Some(v("e0")));
    assert_eq!(s.now_at(ui, "running-saved", name), Some(v("e0")));
    // the configuration at a path without an owner went in
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_node_that_the_saved_copy_does_not_have_goes_away_for_a_known_owner() {
    let dir = dir("known-owner");
    let (mut s, ui) = start(&dir);
    let sysd = s.gives("sysd", "/sys", "sys: {name: r0, mtu: 1500}");
    let portd = s.gives("portd", "/ports", "ports: {port: [{name: e0}]}");
    s.advance(WAIT);
    let gone = change(EditKind::Remove, "/ports/port[name=e0]", None);
    s.ask(ui, Some(2), edit("running", vec![gone], false));
    let apply = s.asked_to(portd, "apply");
    s.says(portd, &apply, Ok(()));
    s.ack_ok(ui, 2);
    s.none(sysd);
    drop(s);
    // the owner starts with the entry again: the saved configuration removes it
    let (mut s, ui) = start(&dir);
    let portd = s.gives("portd", "/ports", "ports: {port: [{name: e0}]}");
    s.advance(WAIT);
    let apply = s.asked_to(portd, "apply");
    let ops: Vec<Op> = apply.entries().into_iter().map(|e| e.0).collect();
    assert_eq!(ops, [Op::Deleted]);
    s.says(portd, &apply, Ok(()));
    assert_eq!(s.now_at(ui, "running", "/ports/port[name=e0]/name"), None);
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_part_of_a_lost_owner_stays_out() {
    let dir = saved("lost-owner", true);
    let (mut s, ui) = start(&dir);
    // the time starts at the first step of the hub
    s.advance(1);
    s.advance(WAIT);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), None);
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("9000")));
    // the owner comes: its part goes in
    let sysd = s.gives("sysd", "/sys", "sys: {name: r0, mtu: 1500}");
    s.advance(WAIT);
    let apply = s.asked_to(sysd, "apply");
    s.says(sysd, &apply, Ok(()));
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_peer_cannot_change_the_saved_copy() {
    let dir = dir("read-only");
    let (mut s, ui) = start(&dir);
    s.put(ui, 2, "running-saved", "/sys/mtu", "9000");
    assert_eq!(response_code(s.take(ui)), (2, Code::BadValue));
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn restore_after_load_needs_saved_data_and_a_schema() {
    let none = schemas::SaveSpec {
        restore: Some("after_load".into()),
        ..schemas::SaveSpec::default()
    };
    let e = hub_saved(|_| {}, Some(none)).err().unwrap();
    assert!(e.contains("need `persist`"), "{e}");
    let dir = dir("no-schema");
    let plain = |c: &mut HubConfig| {
        c.datastores[0].schema = None;
        c.datastores[0].content = "all".into();
    };
    let e = hub_saved(plain, Some(spec(&dir, "after_load")))
        .err()
        .unwrap();
    assert!(e.contains("`restore=after_load` needs a schema"), "{e}");
    let e = hub_saved(|_| {}, Some(spec(&dir, "sometimes")))
        .err()
        .unwrap();
    assert!(e.contains("`restore` is"), "{e}");
}

#[test]
fn the_configuration_at_a_path_without_an_owner_goes_in_after_the_start() {
    let dir = saved("no-owner", false);
    let (mut s, ui) = start(&dir);
    s.advance(1);
    s.advance(WAIT - 1);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), None);
    s.advance(1);
    assert_eq!(s.now_at(ui, "running", "/sys/mtu"), Some(v("9000")));
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_state_of_an_owner_stays_and_the_saved_copy_does_not_take_it() {
    let dir = dir("state");
    // `running` has state too, so it has no candidate
    let start = || {
        let with_state = |c: &mut HubConfig| {
            c.restore_wait_ms = WAIT;
            c.datastores[0].content = "all".into();
            c.datastores.pop();
        };
        let mut s = Sim::of(hub_saved(with_state, Some(spec(&dir, "after_load"))).unwrap());
        let (ui, _) = s.join("ui");
        (s, ui)
    };
    let (mut s, ui) = start();
    s.put(ui, 2, "running", "/clock/zone", "utc");
    s.ack_ok(ui, 2);
    drop(s);
    let (mut s, ui) = start();
    let clockd = s.gives("clockd", "/clock", "clock: {zone: kst, ticks: 5}");
    s.advance(WAIT);
    let apply = s.asked_to(clockd, "apply");
    let changed = (
        Op::Modified,
        "/d:clock/zone".to_owned(),
        Some(v("kst")),
        Some(v("utc")),
    );
    assert_eq!(apply.entries(), [changed]);
    s.says(clockd, &apply, Ok(()));
    assert_eq!(s.now_at(ui, "running", "/clock/ticks"), Some(v("5")));
    // the owner writes its state: the saved copy has configuration only
    s.put(clockd, 5, "running", "/clock/ticks", "6");
    s.ack_ok(clockd, 5);
    assert_eq!(s.now_at(ui, "running", "/clock/ticks"), Some(v("6")));
    assert_eq!(s.now_at(ui, "running-saved", "/clock/ticks"), None);
    assert_eq!(s.now_at(ui, "running-saved", "/clock/zone"), Some(v("utc")));
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_saved_copy_follows_a_read_after_the_saved_configuration_went_in() {
    let dir = saved("read", true);
    let (mut s, ui) = start(&dir);
    let (sysd, _) = s.join("sysd");
    s.manual_load = true;
    s.ask(sysd, Some(1), super::refresh::owner_at(&["/sys"], 100));
    s.ack_ok(sysd, 1);
    let asked = s.load(sysd);
    s.answer_with(sysd, &asked.0, asked.1, "sys: {name: r0, mtu: 1500}");
    assert_eq!(s.loaded(sysd), (None, vec![]));
    // before that, the saved copy keeps its values
    s.read(ui, 5, "/sys", super::refresh::ALL);
    let asked = s.refresh(sysd);
    s.read_gives(sysd, &asked, "sys: {name: r0, mtu: 1600}");
    s.content_for(ui, 5);
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("9000")));
    s.advance(WAIT);
    let apply = s.asked_to(sysd, "apply");
    s.says(sysd, &apply, Ok(()));
    s.read(ui, 6, "/sys", super::refresh::ALL);
    let asked = s.refresh(sysd);
    s.read_gives(sysd, &asked, "sys: {name: r0, mtu: 9001}");
    s.content_for(ui, 6);
    assert_eq!(s.now_at(ui, "running-saved", "/sys/mtu"), Some(v("9001")));
    // a later owner starts the time again, and the value of the read stays
    s.gives("logd", "/clock", "");
    s.advance(WAIT);
    s.none(sysd);
    drop(s);
    std::fs::remove_dir_all(&dir).unwrap();
}
