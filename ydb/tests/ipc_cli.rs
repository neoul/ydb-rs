//! `yhub` and `ypeer` as a user runs them.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

static N: AtomicUsize = AtomicUsize::new(0);

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        let d = std::env::temp_dir().join(format!(
            "ydb-cli-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&d).unwrap();
        Dir(d)
    }

    fn sock(&self) -> String {
        format!("unix://{}", self.0.join("hub.sock").display())
    }

    fn path(&self, f: &str) -> PathBuf {
        self.0.join(f)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wait_for(p: &Path) {
    let end = Instant::now() + Duration::from_secs(10);
    while !p.exists() {
        assert!(Instant::now() < end, "{} did not appear", p.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_gone(p: &Path) {
    let end = Instant::now() + Duration::from_secs(10);
    while p.exists() {
        assert!(Instant::now() < end, "{} did not go away", p.display());
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A hub in the foreground, killed when dropped.
struct Hub(Child);

impl Drop for Hub {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn hub(d: &Dir, extra: &[&str]) -> Hub {
    let c = Command::new(env!("CARGO_BIN_EXE_yhub"))
        .args(["--listen", &d.sock()])
        .args(extra)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&d.path("hub.sock"));
    Hub(c)
}

fn peer(d: &Dir, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock()])
        .args(args)
        .output()
        .unwrap()
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn put_get_peers_and_delete_through_a_hub() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let o = peer(&d, &["info"]);
    assert!(o.status.success(), "{}", err(&o));
    let t = out(&o);
    assert!(
        t.contains("peer: ypeer.") && t.contains("datastore: main\n"),
        "{t}"
    );

    let o = peer(&d, &["merge", "/system/fan", "speed: 10"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["get", "/system/fan"]);
    assert!(out(&o).contains("speed: 10"), "{} {}", out(&o), err(&o));
    // the data was left by a peer that is gone: it stays (put keeps it)
    let o = peer(&d, &["get", "/system"]);
    assert!(out(&o).contains("fan"), "{}", out(&o));

    let o = peer(&d, &["--name", "finder", "peers", "finder"]);
    let t = out(&o);
    assert!(t.contains("finder\tunix\t"), "{t}");
    assert!(t.contains("pid=") && t.contains("uid="), "{t}");

    let o = peer(&d, &["delete", "/system/fan"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["get", "/system/fan"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("nothing there"), "{}", err(&o));

    // `delete` of nothing fails, `remove` of nothing does not
    let o = peer(&d, &["delete", "/system/fan"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("data is missing"), "{}", err(&o));
    let o = peer(&d, &["remove", "/system/fan"]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
fn ypeer_own_accepts_the_write_of_another_peer() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    // `own` holds the owner registration
    let mut s = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "own", "/svc", "--count", "1"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    // the owner gets the write as `apply`, and `own` accepts each one
    let o = peer(&d, &["merge", "/svc", "a: 1"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(out(&peer(&d, &["get", "/svc/a"])).trim(), "1");
    let _ = s.kill();
    let _ = s.wait();
}

#[test]
fn a_write_registers_an_owner_only_with_the_option_owner() {
    let d = Dir::new();
    let file = d.path("s.yang");
    let module = "module s { namespace urn:s; prefix s;
        container stats { config false; leaf rx { type uint32; } } }";
    std::fs::write(&file, module).unwrap();
    let schema = format!("dev={}", file.display());
    let _h = hub(&d, &["--schema", &schema, "-D", "main:schema=dev"]);
    // a state node has no owner: the write is refused
    let o = peer(&d, &["merge", "/stats", "rx: 1"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("(not_owner)"), "{}", err(&o));
    for command in [&["delete", "/stats/rx"][..], &["remove", "/stats/rx"]] {
        let o = peer(&d, command);
        assert!(err(&o).contains("(not_owner)"), "{command:?} {}", err(&o));
    }
    // with `--owner`, the peer registers as the owner of the path first
    let o = peer(&d, &["--owner", "merge", "/stats", "rx: 1"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["get", "/stats/rx"]);
    assert!(out(&o).contains('1'), "{}", out(&o));
    let o = peer(&d, &["--owner", "delete", "/stats/rx"]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
fn the_option_group_puts_an_owner_in_a_group() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let own = |group: &str| {
        let c = Command::new(env!("CARGO_BIN_EXE_ypeer"))
            .args(["--addr", &d.sock(), "--group", group, "own", "/svc"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
        c
    };
    let mut s = own("svc");
    // a peer of another group, or without a group, owns the same path too
    for other in [&["--group", "other"][..], &[]] {
        let args = [other, &["--owner", "merge", "/svc", "a: 1"]].concat();
        let o = peer(&d, &args);
        assert!(o.status.success(), "{other:?} {}", err(&o));
    }
    // A peer of the same group registers and waits: it is not the owner now. Its write
    // goes to the active peer as `apply`, and `own` accepts it.
    let o = peer(&d, &["--group", "svc", "--owner", "merge", "/svc", "a: 2"]);
    assert!(o.status.success(), "{}", err(&o));
    let _ = s.kill();
    let _ = s.wait();
}

#[test]
fn ypeer_own_answers_each_call_with_the_reply() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let s = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args([
            "--addr",
            &d.sock(),
            "own",
            "/svc",
            "/tool",
            "--reply",
            "state: reset",
            "-c",
            "3",
        ])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let o = peer(&d, &["call", "/svc/reset", "kind: hard"]);
    assert!(out(&o).contains("state: reset"), "{} {}", out(&o), err(&o));
    // each PATH has the owner
    let o = peer(&d, &["call", "/tool/run"]);
    assert!(out(&o).contains("state: reset"), "{} {}", out(&o), err(&o));
    let o = peer(&d, &["call", "/svc/x", "a: 1"]);
    assert!(o.status.success());
    let o = s.wait_with_output().unwrap();
    let t = String::from_utf8_lossy(&o.stdout);
    assert_eq!(t.matches("call ").count(), 3, "{t}");
}

#[test]
fn ypeer_own_without_the_option_reply_gets_no_call() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let a = applier(&d, &["/svc"]);
    let o = peer(&d, &["call", "/svc/x", "a: 1"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("no_owner"), "{}", err(&o));
    stop(a);
}

#[test]
fn an_argument_that_is_not_a_path_is_refused_where_a_path_goes() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    // each function of the owner is an option, so a text after the path is an error
    let o = peer(&d, &["own", "/svc", "state: reset"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("`state: reset` is not a PATH"),
        "{}",
        err(&o)
    );
    let o = peer(&d, &["own"]);
    assert!(err(&o).contains("PATH"), "{}", err(&o));
    // the commands that `own` replaces
    for old in ["serve", "provide", "apply"] {
        let o = peer(&d, &[old, "/a", "true"]);
        assert!(!o.status.success());
        assert!(err(&o).contains("unknown command"), "{}", err(&o));
    }
    // nothing is registered
    let o = peer(&d, &["peers"]);
    assert!(
        !out(&o).contains("/svc") && !out(&o).contains("/a"),
        "{}",
        out(&o)
    );
}

#[test]
fn a_request_without_an_owner_fails_with_its_code() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let o = peer(&d, &["call", "/nobody", "--timeout", "500"]);
    assert!(!o.status.success());
    assert!(
        err(&o).contains("protocol operation-failed (no_owner): nobody owns"),
        "{}",
        err(&o)
    );
}

#[test]
fn watch_prints_the_current_content_and_changes() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    peer(&d, &["merge", "/a/b", "v: 1"]);
    let w = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "watch", "/a/**", "-c", "3"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    peer(&d, &["merge", "/a/b", "v: 2"]);
    let o = w.wait_with_output().unwrap();
    let t = String::from_utf8_lossy(&o.stdout);
    assert!(
        t.contains("change /a\n") || t.contains("change /a/b\n") || t.contains("change /a"),
        "{t}"
    );
    assert!(t.contains("synced"), "{t}");
    assert!(t.contains("v: 2"), "{t}");
}

#[test]
fn watch_marks_each_part_of_a_content_but_the_last() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let members: Vec<String> = (0..40).map(|i| format!("k{i}: v{i:040}")).collect();
    let yaml = format!("{{{}}}", members.join(", "));
    assert!(peer(&d, &["merge", "/a", &yaml]).status.success());
    // the first line of each message
    let first_lines = |text: &str| -> Vec<String> {
        let lines = text
            .lines()
            .filter(|l| !l.starts_with('k') && !l.is_empty());
        lines.map(str::to_owned).collect()
    };
    // the content in one message has no mark
    let whole = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "watch", "/a/**", "-c", "2"])
        .output()
        .unwrap();
    assert_eq!(first_lines(&out(&whole)), ["change /a", "synced"]);
    // the content in parts: each part but the last has the mark
    let parts = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "--max-frame", "1024"])
        .args(["watch", "/a/**", "-c", "4"])
        .output()
        .unwrap();
    let lines = first_lines(&out(&parts));
    assert_eq!(
        lines,
        [
            "change /a (more)",
            "change /a (more)",
            "change /a",
            "synced"
        ],
        "{}",
        out(&parts)
    );
    assert_eq!(out(&parts).matches(": v").count(), 40);
}

#[test]
fn bad_peer_commands_fail_with_a_message() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    for args in [
        &["get"][..],
        &["merge", "/a"],
        &["frobnicate"],
        &["--bogus", "info"],
        &["--datastore", "nope", "get", "/a"],
        &["--priority", "high", "info"],
        &["merge", "a/b", "x: 1"],
        &["merge", "/a", "[unclosed"],
        &[],
    ] {
        let o = peer(&d, args);
        assert!(!o.status.success(), "{args:?} succeeded");
        assert!(!err(&o).is_empty(), "{args:?}: no message");
    }
    // no hub at the address
    let o = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", "unix:///nonexistent/hub.sock", "info"])
        .output()
        .unwrap();
    assert!(!o.status.success());
}

#[test]
fn the_hub_takes_datastores_and_lease_options() {
    let d = Dir::new();
    let _h = hub(
        &d,
        &[
            "--datastore",
            "one",
            "-D",
            "two",
            "--lease-default",
            "2000",
            "--id",
            "hub-x",
        ],
    );
    let o = peer(&d, &["info"]);
    let t = out(&o);
    assert!(
        t.contains("hub: hub-x")
            && t.contains("datastore: one\n")
            && t.contains("datastore: two\n"),
        "{t}"
    );
    assert!(t.contains("lease_ms: 2000"), "{t}");
    let o = peer(&d, &["--datastore", "two", "merge", "/a", "x: 1"]);
    assert!(o.status.success(), "{}", err(&o));
}

#[test]
fn the_hub_refuses_bad_options_and_a_taken_address() {
    let d = Dir::new();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_yhub"))
            .args(args)
            .output()
            .unwrap()
    };
    for args in [
        &["--bogus"][..],
        &["--listen"],
        &["--lease-min", "soon"],
        &["--lease-min", "0"],
        // a peer that comes back waits: the hub has no such time (docs/write-rule-design.md)
        &["--preempt-grace", "0"],
        // the registrations say who writes, not a setting (docs/write-rule-design.md)
        &["--datastore", "a:write_permission=any"],
        &["--datastore", "a:schema=device"],
        &["--datastore", "a:colour=red"],
        &["--listen", "carrier-pigeon://x"],
        &["--max-frame", "10"],
        &["--max-frame", "33554433"],
        &["--txn-timeout", "soon"],
        &["--txn-timeout", "0"],
        &["--txn-timeout", "60001"],
        &["--owner-edit", "maybe"],
        &["--owner-edit"],
    ] {
        let o = run(args);
        assert!(!o.status.success(), "{args:?} succeeded");
        assert!(
            String::from_utf8_lossy(&o.stderr).contains("yhub:"),
            "{args:?}"
        );
    }
    assert!(run(&["--help"]).status.success());
    // an option with a good value starts the hub
    let _h = hub(&d, &["--txn-timeout", "60000"]);
    let o = run(&["--listen", &d.sock()]);
    assert!(!o.status.success(), "the address is taken");
}

#[test]
fn the_hub_runs_as_a_daemon_and_stops_on_sigterm() {
    let d = Dir::new();
    let o = Command::new(env!("CARGO_BIN_EXE_yhub"))
        .args(["--daemon", "--listen", &d.sock()])
        .args(["--pid-file", d.path("hub.pid").to_str().unwrap()])
        .args(["--log-file", d.path("hub.log").to_str().unwrap()])
        .output()
        .unwrap();
    assert!(o.status.success(), "{}", err(&o));
    wait_for(&d.path("hub.sock"));
    wait_for(&d.path("hub.pid"));
    let pid: i32 = std::fs::read_to_string(d.path("hub.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(pid > 0 && pid as u32 != std::process::id());
    // it works while detached
    let o = peer(&d, &["merge", "/a", "x: 1"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(out(&peer(&d, &["get", "/a"])).contains("x: 1"));
    // SAFETY: `pid` is the daemon this test started.
    assert_eq!(unsafe { libc_kill(pid, 15) }, 0);
    wait_gone(&d.path("hub.sock"));
    wait_gone(&d.path("hub.pid"));
    let log = std::fs::read_to_string(d.path("hub.log")).unwrap();
    assert!(log.contains("serving") && log.contains("stopping"), "{log}");
}

extern "C" {
    #[link_name = "kill"]
    fn libc_kill(pid: i32, sig: i32) -> i32;
}

#[test]
fn a_daemon_that_cannot_listen_reports_it_before_it_detaches() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let o = Command::new(env!("CARGO_BIN_EXE_yhub"))
        .args(["--daemon", "--listen", &d.sock()])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(!err(&o).is_empty());
}

#[test]
fn ypeer_uses_the_first_datastore_of_the_hub_when_none_is_named() {
    let d = Dir::new();
    let _h = hub(&d, &["--datastore", "alpha", "--datastore", "beta"]);
    let o = peer(&d, &["merge", "/a", "x: 1"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["--datastore", "alpha", "get", "/a/x"]);
    assert!(out(&o).contains('1'), "{}", out(&o));
    // the other datastore does not have the data
    let o = peer(&d, &["--datastore", "beta", "get", "/a/x"]);
    assert!(!o.status.success() || !out(&o).contains('1'));
}

#[test]
fn ypeer_refuses_a_datastore_that_the_hub_does_not_have() {
    let d = Dir::new();
    let _h = hub(&d, &["--datastore", "alpha"]);
    let o = peer(&d, &["--datastore", "main", "get", "/a"]);
    assert!(!o.status.success());
    let e = err(&o);
    assert!(
        e.contains("no datastore `main`") && e.contains("alpha"),
        "{e}"
    );
    // `info` and `find` need no datastore
    assert!(peer(&d, &["info"]).status.success());
    assert!(peer(&d, &["peers"]).status.success());
}

#[test]
fn get_warns_about_stale_data_on_standard_error() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let o = peer(
        &d,
        // an owner that is lost leaves its data stale
        &[
            "--owner",
            "merge",
            "/sys/fan",
            "speed: 10",
            "--on-lost",
            "stale",
        ],
    );
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["get", "/sys"]);
    assert!(out(&o).contains("speed: 10"), "{}", err(&o));
    assert!(err(&o).contains("stale: /sys/fan"), "{}", err(&o));
    let o = peer(&d, &["get", "/other"]);
    assert!(!err(&o).contains("stale"), "{}", err(&o));
}

#[test]
fn any_datastore_is_written_without_a_owner_and_locked_by_a_command() {
    use std::io::BufRead;
    let d = Dir::new();
    let _h = hub(&d, &["-D", "running"]);
    let o = peer(&d, &["merge", "/a", "v: 1"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["delete", "/a/v"]);
    assert!(o.status.success(), "{}", err(&o));

    let mut l = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "lock"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    std::io::BufReader::new(l.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "locked running\n");
    let o = peer(&d, &["merge", "/a", "v: 2"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("protocol in-use (in_use):"), "{}", err(&o));
    let o = peer(&d, &["lock"]);
    assert!(
        err(&o).contains("protocol lock-denied (lock_denied):"),
        "{}",
        err(&o)
    );
    let _ = l.kill();
    let _ = l.wait();
    let end = Instant::now() + Duration::from_secs(10);
    while !peer(&d, &["merge", "/a", "v: 3"]).status.success() {
        assert!(Instant::now() < end, "the lock stayed");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn yhub_loads_a_schema_and_ypeer_is_told_what_is_invalid() {
    let d = Dir::new();
    let file = d.path("t.yang");
    std::fs::write(
        &file,
        "module t { namespace urn:t; prefix t; container sys { leaf level { type uint8; } } }",
    )
    .unwrap();
    let schema = format!("device={}", file.display());
    let _h = hub(&d, &["--schema", &schema, "-D", "main:schema=device"]);
    let o = peer(&d, &["info"]);
    assert!(out(&o).contains("main (schema device)"), "{}", out(&o));
    let o = peer(&d, &["merge", "/sys/level", "3"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["merge", "/sys/level", "many"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("invalid"), "{}", err(&o));
}

// The setting `owner_edit` of the hub (docs/owner-edit-design.md).
#[test]
fn yhub_takes_the_push_of_an_owner_as_the_setting_owner_edit_tells() {
    const LIMIT: &str = "module t { yang-version 1.1; namespace urn:t; prefix t;
      container sys { leaf level { type uint8; must '. > 5'; } } }";
    let push = |d: &Dir, value: &str| peer(d, &["--owner", "merge", "/sys/level", value]);
    let start = |d: &Dir, extra: &[&str]| {
        std::fs::write(d.path("t.yang"), LIMIT).unwrap();
        let schema = format!("device={}", d.path("t.yang").display());
        let all = [&["--schema", &schema, "-D", "main:schema=device"], extra].concat();
        hub(d, &all)
    };
    // without the setting, the hub accepts: the value that breaks the `must` is a warning
    let d = Dir::new();
    let _h = start(&d, &[]);
    let o = push(&d, "3");
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        err(&o).contains("warning: invalid: /sys/level"),
        "{}",
        err(&o)
    );
    assert_eq!(out(&peer(&d, &["get", "/sys/level"])).trim(), "3");
    let o = push(&d, "9");
    assert!(o.status.success() && err(&o).is_empty(), "{}", err(&o));
    // the option `ask`: the same value is an error
    let d = Dir::new();
    let _h = start(&d, &["--owner-edit", "ask"]);
    let o = push(&d, "3");
    assert!(!o.status.success());
    assert!(err(&o).contains("invalid"), "{}", err(&o));
    assert!(push(&d, "9").status.success());
    // the key of the configuration file
    let d = Dir::new();
    let file = d.path("yhub.yaml");
    std::fs::write(&file, "owner_edit: ask\n").unwrap();
    let _h = start(&d, &["--config", file.to_str().unwrap()]);
    assert!(!push(&d, "3").status.success());
    // another value of the key: the hub does not start
    let d = Dir::new();
    let file = d.path("yhub.yaml");
    std::fs::write(&file, "owner_edit: maybe\n").unwrap();
    let o = Command::new(env!("CARGO_BIN_EXE_yhub"))
        .args(["--listen", &d.sock(), "--config", file.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(!o.status.success());
    assert!(err(&o).contains("owner_edit"), "{}", err(&o));
}

// The hub saves nothing: the storage peer does (docs/storage-peer-design.md).
#[test]
fn yhub_refuses_the_options_and_the_keys_that_saved_a_datastore() {
    let d = Dir::new();
    let file = d.path("yhub.yaml");
    let refused = |args: &[&str], name: &str| {
        let mut hub = Command::new(env!("CARGO_BIN_EXE_yhub"))
            .args(["--listen", &d.sock()])
            .args(args)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while hub.try_wait().unwrap().is_none() {
            if std::time::Instant::now() > end {
                hub.kill().unwrap();
                hub.wait().unwrap();
                panic!("the hub started with {args:?}");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let o = hub.wait_with_output().unwrap();
        assert!(!o.status.success(), "{args:?}");
        // the first line is the error, and the usage can follow it
        let text = err(&o);
        let first = text.lines().next().unwrap_or_default();
        assert!(first.contains(name), "{args:?}: {text}");
    };
    for (setting, name) in [
        ("main:persist=x", "persist"),
        ("main:persist_content=all", "persist_content"),
        ("main:restore=stale", "restore"),
    ] {
        refused(&["-D", setting], name);
    }
    refused(&["--persist-thread"], "--persist-thread");
    refused(&["--restore-wait", "5"], "--restore-wait");
    for (text, name) in [
        ("datastores: {main: {persist: x}}\n", "persist"),
        ("restore_wait: 5\n", "restore_wait"),
        ("persist_thread: wait\n", "persist_thread"),
    ] {
        std::fs::write(&file, text).unwrap();
        refused(&["--config", file.to_str().unwrap()], name);
    }
}

#[test]
fn yhub_serves_its_peers_with_io_threads() {
    let d = Dir::new();
    let _hub = hub(&d, &["--io-threads", "2"]);
    let o = peer(&d, &["merge", "/a", "v: 1"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["get", "/a"]);
    assert!(out(&o).contains("v: 1"), "{} {}", out(&o), err(&o));
    for bad in ["many", "65"] {
        let o = Command::new(env!("CARGO_BIN_EXE_yhub"))
            .args(["--listen", &Dir::new().sock(), "--io-threads", bad])
            .output()
            .unwrap();
        assert!(!o.status.success(), "{bad}");
    }
}

#[test]
fn ypeer_says_which_constraint_failed() {
    let d = Dir::new();
    let file = d.path("m.yang");
    std::fs::write(
        &file,
        "module m { namespace urn:m; prefix m; leaf n { type uint8; } }",
    )
    .unwrap();
    let schema = format!("m={}", file.display());
    let _hub = hub(&d, &["--schema", &schema, "-D", "main:schema=m"]);
    let o = peer(&d, &["merge", "/n", "1"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(!err(&o).contains("error"), "{}", err(&o));
    let o = peer(&d, &["merge", "/n", "x"]);
    assert!(!o.status.success());
    let e = err(&o);
    assert!(
        e.contains("ypeer: schema invalid-value (invalid): /n: `x`"),
        "{e}"
    );
}

#[test]
fn ypeer_takes_a_max_frame_up_to_32_mib() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let ok = peer(&d, &["--max-frame", "33554432", "info"]);
    assert!(ok.status.success(), "{}", err(&ok));
    for bad in ["33554433", "10", "much"] {
        let o = peer(&d, &["--max-frame", bad, "info"]);
        assert!(!o.status.success(), "{bad}");
        assert!(err(&o).contains("max"), "{bad}: {}", err(&o));
    }
}

/// `ypeer own /stats --refresh 1` in the background. `command` gives its data.
fn stats(d: &Dir, command: &str, args: &[&str]) -> Child {
    let c = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "own", "/stats", "--refresh", "1"])
        .args(["--get", command])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    c
}

#[test]
fn ypeer_own_gives_the_output_of_its_command_at_each_get() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let count = d.path("count");
    let cmd = format!(
        "echo x >> {0}; echo \"stats: {{rx: $(wc -l < {0})}}\"",
        count.display()
    );
    let s = stats(&d, &cmd, &["-c", "2"]);
    // the first request comes after the registration
    let o = peer(&d, &["get", "/stats"]);
    assert_eq!(out(&o).trim(), "rx: 2", "{}", err(&o));
    std::thread::sleep(Duration::from_millis(150));
    let o = peer(&d, &["get", "/stats/rx"]);
    assert_eq!(out(&o).trim(), "3", "{}", err(&o));
    let o = s.wait_with_output().unwrap();
    assert!(o.status.success(), "{}", err(&o));
    let want = "get /stats (initial)\nget /stats\nget /stats/rx\n";
    assert_eq!(out(&o), want);
}

#[test]
fn the_command_of_a_get_knows_its_paths_and_the_first_request() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let log = d.path("log");
    let cmd = format!("echo \"$YDB_INITIAL\" $YDB_PATHS >> {}", log.display());
    let a = applier(&d, &["/a", "/b", "--get", &cmd, "--refresh", "1"]);
    peer(&d, &["get", "/b/x"]);
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(text, "1 /a /b\n0 /b/x\n");
    // `find` shows how often the hub asks
    let t = out(&peer(&d, &["peers"]));
    assert!(t.contains("\t/a /b\trefresh_ms=1\n"), "{t}");
    stop(a);
}

#[test]
fn ypeer_own_without_refresh_gives_its_data_one_time() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let log = d.path("log");
    let cmd = format!("echo x >> {}; echo 'a: {{b: 1}}'", log.display());
    let a = applier(&d, &["/a", "--get", &cmd]);
    for _ in 0..2 {
        assert_eq!(out(&peer(&d, &["get", "/a/b"])).trim(), "1");
    }
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "x\n");
    stop(a);
}

#[test]
fn ypeer_get_names_the_paths_that_are_not_refreshed() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let mut s = stats(&d, "[ $YDB_INITIAL = 1 ]", &[]);
    let o = peer(&d, &["get", "/stats"]);
    assert!(
        err(&o).contains("ypeer: unrefreshed: /stats"),
        "{}",
        err(&o)
    );
    let _ = s.kill();
    let _ = s.wait();
}

#[test]
fn ypeer_own_refuses_a_refresh_without_a_command_and_a_bad_time() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let o = peer(&d, &["own", "/stats", "--refresh", "100"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("--refresh needs --get"), "{}", err(&o));
    for bad in ["soon", "0"] {
        let o = peer(&d, &["own", "/stats", "--get", "true", "--refresh", bad]);
        assert!(!o.status.success());
        assert!(err(&o).contains("refresh"), "{}", err(&o));
    }
}

#[test]
fn yhub_refresh_min_keeps_the_owner_from_being_asked_again() {
    let d = Dir::new();
    let _h = hub(&d, &["--refresh-min", "60000"]);
    let count = d.path("count");
    let cmd = format!(
        "echo x >> {0}; echo \"stats: {{rx: $(wc -l < {0})}}\"",
        count.display()
    );
    let mut s = stats(&d, &cmd, &[]);
    peer(&d, &["get", "/stats"]);
    std::thread::sleep(Duration::from_millis(150));
    let o = peer(&d, &["get", "/stats/rx"]);
    assert_eq!(out(&o).trim(), "2", "{}", err(&o));
    let _ = s.kill();
    let _ = s.wait();
    let bad = Command::new(env!("CARGO_BIN_EXE_yhub"))
        .args(["--refresh-min", "soon"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
}

#[test]
fn ypeer_own_keeps_its_lease_while_its_command_runs() {
    let d = Dir::new();
    let _h = hub(&d, &["--lease-default", "1000"]);
    let mut s = stats(
        &d,
        "[ $YDB_INITIAL = 1 ] || sleep 2.5; echo 'stats: {rx: 7}'",
        &[],
    );
    let o = peer(&d, &["-T", "8000", "get", "/stats/rx"]);
    assert_eq!(out(&o).trim(), "7", "{}", err(&o));
    assert!(!err(&o).contains("unrefreshed"), "{}", err(&o));
    assert!(s.try_wait().unwrap().is_none(), "the owner ended");
    let _ = s.kill();
    let _ = s.wait();
}

#[test]
fn ypeer_own_stops_a_command_that_runs_past_the_get() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let first = d.path("first");
    let cmd = format!(
        "[ $YDB_INITIAL = 1 ] && exit; if [ ! -e {0} ]; then touch {0}; sleep 30; fi; \
         echo 'stats: {{rx: 9}}'",
        first.display()
    );
    let mut s = stats(&d, &cmd, &[]);
    let o = peer(&d, &["-T", "300", "get", "/stats"]);
    assert!(err(&o).contains("unrefreshed"), "{}", err(&o));
    std::thread::sleep(Duration::from_millis(500));
    let begin = std::time::Instant::now();
    let o = peer(&d, &["-T", "3000", "get", "/stats/rx"]);
    assert_eq!(out(&o).trim(), "9", "{}", err(&o));
    assert!(begin.elapsed() < Duration::from_secs(3));
    let _ = s.kill();
    let _ = s.wait();
}

#[test]
fn ypeer_own_ends_at_sigterm_while_its_command_runs() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let mut s = stats(&d, "[ $YDB_INITIAL = 1 ] || sleep 30", &[]);
    let addr = d.sock();
    let reader = std::thread::spawn(move || {
        Command::new(env!("CARGO_BIN_EXE_ypeer"))
            .args(["--addr", &addr, "-T", "20000", "get", "/stats"])
            .output()
            .unwrap()
    });
    std::thread::sleep(Duration::from_millis(500));
    unsafe { libc::kill(s.id() as libc::pid_t, libc::SIGTERM) };
    let begin = std::time::Instant::now();
    while s.try_wait().unwrap().is_none() {
        assert!(
            begin.elapsed() < Duration::from_secs(3),
            "no end at SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = reader.join();
}

#[test]
fn ypeer_own_replaces_the_data_with_the_output() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let count = d.path("count");
    // the first output has rx and tx, the second only rx, the third nothing
    let cmd = format!(
        "[ $YDB_INITIAL = 1 ] && exit; echo x >> {0}; n=$(wc -l < {0}); \
         if [ $n = 1 ]; then echo 'stats: {{rx: 1, tx: 1}}'; \
         elif [ $n = 2 ]; then echo 'stats: {{rx: 2}}'; fi",
        count.display()
    );
    let mut s = stats(&d, &cmd, &[]);
    let o = peer(&d, &["get", "/stats"]);
    assert!(out(&o).contains("tx: 1"), "{}", err(&o));
    std::thread::sleep(Duration::from_millis(150));
    let o = peer(&d, &["get", "/stats"]);
    assert!(out(&o).contains("rx: 2"), "{}", out(&o));
    assert!(!out(&o).contains("tx"), "{}", out(&o));
    std::thread::sleep(Duration::from_millis(150));
    let o = peer(&d, &["get", "/stats/rx"]);
    assert!(
        out(&o).trim().is_empty() || out(&o).contains("null"),
        "{}",
        out(&o)
    );
    assert!(!err(&o).contains("unrefreshed"), "{}", err(&o));
    let _ = s.kill();
    let _ = s.wait();
}

/// A hub with the datastore `running`, which each peer writes, its candidate, and the
/// module `t` (docs/transaction-design.md).
fn apply_hub(d: &Dir) -> Hub {
    let file = d.path("t.yang");
    std::fs::write(
        &file,
        "module t { namespace urn:t; prefix t; container sys { leaf level { type uint8; }
           list port { key name; leaf name { type string; } leaf-list tag { type string; } } } }",
    )
    .unwrap();
    let schema = format!("device={}", file.display());
    let settings = "schema=device,content=config";
    let running = format!("running:{settings}");
    let candidate = format!("candidate:{settings},commit_to=running");
    hub(d, &["--schema", &schema, "-D", &running, "-D", &candidate])
}

/// `ypeer own` with `args`, as a program that runs.
fn applier(d: &Dir, args: &[&str]) -> Child {
    let c = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "own"])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    c
}

fn stop(mut c: Child) {
    let _ = c.kill();
    let _ = c.wait();
}

#[test]
fn ypeer_own_apply_runs_its_command_for_a_change() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let log = d.path("log");
    let command = format!("cat >> {0}; echo end >> {0}", log.display());
    let a = applier(&d, &["/sys", "--apply", &command]);
    // a node that is new has no old value
    let o = peer(&d, &["merge", "/sys/level", "5"]);
    assert!(o.status.success(), "{}", err(&o));
    let text = std::fs::read_to_string(&log).unwrap();
    let made = "- op: created\n  path: \"/t:sys/level\"\n  new: 5\nend\n";
    assert_eq!(text, made);
    let o = peer(&d, &["merge", "/sys/level", "6"]);
    assert!(o.status.success(), "{}", err(&o));
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.ends_with("- op: modified\n  path: \"/t:sys/level\"\n  old: 5\n  new: 6\nend\n"),
        "{text}"
    );
    assert_eq!(out(&peer(&d, &["get", "/sys/level"])).trim(), "6");
    // a node that goes has no new value
    let o = peer(&d, &["delete", "/sys/level"]);
    assert!(o.status.success(), "{}", err(&o));
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.ends_with("end\n- op: deleted\n  path: \"/t:sys/level\"\n  old: 6\nend\n"),
        "{text}"
    );
    stop(a);
}

#[test]
fn ypeer_own_apply_at_the_root_gives_the_differences_below_it() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let log = d.path("log");
    let command = format!("cat >> {}", log.display());
    let a = applier(&d, &["/", "--apply", &command]);
    let o = peer(&d, &["merge", "/sys/level", "5"]);
    assert!(o.status.success(), "{}", err(&o));
    // the path has the name of the module, as the path of a notice
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(text, "- op: created\n  path: \"/t:sys/level\"\n  new: 5\n");
    assert_eq!(out(&peer(&d, &["get", "/"])), "sys:\n  level: 5\n");
    stop(a);
}

#[test]
fn ypeer_own_apply_with_more_than_one_path_gives_only_the_nodes_that_change() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let o = peer(
        &d,
        &["merge", "/sys", "{level: 1, port: [{name: a, tag: [x]}]}"],
    );
    assert!(o.status.success(), "{}", err(&o));
    let log = d.path("log");
    let command = format!("cat >> {}", log.display());
    let a = applier(
        &d,
        &["/sys/port[name=*]/tag", "/sys/level", "--apply", &command],
    );
    // one command for one change, with the two nodes
    let o = peer(
        &d,
        &["merge", "/sys", "{level: 2, port: [{name: b, tag: [up]}]}"],
    );
    assert!(o.status.success(), "{}", err(&o));
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        text,
        "- op: created\n  path: \"/t:sys/port[name=b]/tag[.=up]\"\n  new: up\n\
         - op: modified\n  path: \"/t:sys/level\"\n  old: 1\n  new: 2\n"
    );
    // `find` shows the registration of the peer that applies
    let o = peer(&d, &["peers", "ypeer"]);
    let t = out(&o);
    let line = "\t1\trunning\towner\t\t0\t/sys/port[name=*]/tag /sys/level\n";
    assert!(t.contains(line), "{t}");
    stop(a);
    // a path that is no path of the schema
    let o = peer(&d, &["own", "/sys/level", "/sys/nothing"]);
    assert!(err(&o).contains("bad_value"), "{}", err(&o));
}

#[test]
fn ypeer_own_apply_answers_the_error_of_a_command_that_fails() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let a = applier(
        &d,
        &[
            "/sys",
            "--apply",
            "echo 'the fan is broken' >&2; echo more >&2; exit 3",
        ],
    );
    let o = peer(&d, &["merge", "/sys/level", "5"]);
    assert!(!o.status.success());
    let e = err(&o);
    assert!(
        e.contains("invalid") && e.contains("the fan is broken"),
        "{e}"
    );
    assert!(!e.contains("more"), "{e}");
    assert!(!peer(&d, &["get", "/sys/level"]).status.success());
    stop(a);
}

#[test]
fn ypeer_own_apply_runs_its_check_command_before_the_command() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let log = d.path("log");
    let command = format!("echo applied >> {}", log.display());
    let check = "if grep -q 'new: 9'; then echo 'no nine' >&2; exit 1; fi";
    let a = applier(&d, &["/sys", "--apply", &command, "--check", check]);
    let o = peer(&d, &["merge", "/sys/level", "5"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["merge", "/sys/level", "9"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("no nine"), "{}", err(&o));
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "applied\n");
    stop(a);
}

#[test]
fn ypeer_own_apply_runs_its_command_again_with_the_differences_the_other_way() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let log = d.path("log");
    let command = format!("cat >> {0}; echo end >> {0}", log.display());
    let first = applier(&d, &["/sys/level", "--apply", &command, "--priority", "10"]);
    let last = applier(
        &d,
        &["/sys/port[name=p1]", "--apply", "exit 1", "--priority", "1"],
    );
    let o = peer(&d, &["merge", "/sys", "{level: 5, port: [{name: p1}]}"]);
    assert!(!o.status.success());
    // the hub takes the change back: the command runs again, with the new value as old
    let want = "- op: created\n  path: \"/t:sys/level\"\n  new: 5\nend\n\
                - op: deleted\n  path: \"/t:sys/level\"\n  old: 5\nend\n";
    let mut text = String::new();
    for _ in 0..100 {
        text = std::fs::read_to_string(&log).unwrap_or_default();
        if text == want {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(text, want);
    stop(first);
    stop(last);
}

#[test]
fn ypeer_merge_and_commit_take_a_time_limit_for_the_owners() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let a = applier(&d, &["/sys", "--apply", "sleep 0.7"]);
    let o = peer(&d, &["-T", "100", "merge", "/sys/level", "5"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("timeout"), "{}", err(&o));
    std::thread::sleep(Duration::from_millis(1500));
    let o = peer(&d, &["-T", "5000", "merge", "/sys/level", "5"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["-T", "0", "merge", "/sys/level", "6"]);
    assert!(err(&o).contains("bad_value"), "{}", err(&o));
    // a commit
    let o = peer(&d, &["-D", "candidate", "merge", "/sys/level", "7"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["-D", "candidate", "-T", "100", "commit"]);
    assert!(err(&o).contains("timeout"), "{}", err(&o));
    std::thread::sleep(Duration::from_millis(1500));
    let o = peer(&d, &["-D", "candidate", "-T", "5000", "commit"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(
        out(&peer(&d, &["-D", "running", "get", "/sys/level"])).trim(),
        "7"
    );
    stop(a);
}

#[test]
fn ypeer_own_without_a_check_command_is_not_asked_to_check() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let a = applier(&d, &["/sys/level"]);
    let t = out(&peer(&d, &["peers"]));
    assert!(t.contains("\towner\t\t0\t/sys/level\n"), "{t}");
    stop(a);
    let a = applier(&d, &["/sys/level", "--check", "true", "--reply", "ok"]);
    let t = out(&peer(&d, &["peers"]));
    assert!(t.contains("\towner\tcall,check\t0\t/sys/level\n"), "{t}");
    stop(a);
}

#[test]
fn ypeer_own_apply_gives_a_value_with_members_below_its_name() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let log = d.path("log");
    let command = format!("cat >> {}", log.display());
    let a = applier(&d, &["/sys", "--apply", &command]);
    // a list entry with one member: `new: name: a` in one line is not YAML
    let o = peer(&d, &["merge", "/sys/port[name=a]", "{name: a}"]);
    assert!(o.status.success(), "{}", err(&o));
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(
        text,
        "- op: created\n  path: \"/t:sys/port[name=a]\"\n  new:\n    name: a\n"
    );
    std::fs::remove_file(&log).unwrap();
    let o = peer(&d, &["merge", "/sys/port[name=b]", "{name: b, tag: [x]}"]);
    assert!(o.status.success(), "{}", err(&o));
    let text = std::fs::read_to_string(&log).unwrap();
    let entry = "- op: created\n  path: \"/t:sys/port[name=b]\"\n  new:\n    name: b\n    tag:\n      - x\n";
    assert_eq!(text, entry);
    // an owner of a leaf gets a value of one line after the name
    std::fs::remove_file(&log).unwrap();
    let leaf = applier(&d, &["/sys/level", "--apply", &command]);
    let o = peer(&d, &["merge", "/sys/level", "5"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["merge", "/sys/level", "6"]);
    assert!(o.status.success(), "{}", err(&o));
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.contains("- op: modified\n  path: \"/t:sys/level\"\n  old: 5\n  new: 6\n"),
        "{text}"
    );
    stop(leaf);
    stop(a);
}

#[test]
fn ypeer_own_apply_answers_when_its_command_leaves_a_process_that_runs() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    // the process in the background keeps the pipes of the command open
    let a = applier(&d, &["/sys", "--apply", "sleep 6 &"]);
    let begin = std::time::Instant::now();
    let o = peer(&d, &["merge", "/sys/level", "5"]);
    assert!(o.status.success(), "{}", err(&o));
    assert!(
        begin.elapsed() < Duration::from_secs(3),
        "{:?}",
        begin.elapsed()
    );
    // and the program serves the next change
    let o = peer(&d, &["merge", "/sys/level", "6"]);
    assert!(o.status.success(), "{}", err(&o));
    stop(a);
}

#[test]
fn ypeer_get_gives_the_configuration_or_the_state() {
    let d = Dir::new();
    let file = d.path("t.yang");
    std::fs::write(
        &file,
        "module t { namespace urn:t; prefix t; container sys { leaf level { type uint8; } }
           container stats { config false; leaf up { type uint32; } } }",
    )
    .unwrap();
    let schema = format!("device={}", file.display());
    let _h = hub(
        &d,
        &[
            "--schema",
            &schema,
            "-D",
            "main:schema=device",
            "-D",
            "plain",
        ],
    );
    let o = peer(&d, &["merge", "/sys/level", "3"]);
    assert!(o.status.success(), "{}", err(&o));
    let o = peer(&d, &["--owner", "merge", "/stats/up", "7"]);
    assert!(o.status.success(), "{}", err(&o));
    let get = |content: &str| out(&peer(&d, &["--content", content, "get", "/"]));
    assert_eq!(get("config"), "sys:\n  level: 3\n");
    assert_eq!(get("state"), "stats:\n  up: 7\n");
    assert_eq!(get("all"), "stats:\n  up: 7\nsys:\n  level: 3\n");
    // a kind that is not there, and a datastore without a schema
    let o = peer(&d, &["--content", "some", "get", "/"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("all, config or state"), "{}", err(&o));
    let o = peer(
        &d,
        &["--datastore", "plain", "--content", "state", "get", "/"],
    );
    assert!(!o.status.success());
    assert!(err(&o).contains("bad_value"), "{}", err(&o));
}

#[test]
fn ypeer_own_with_get_gives_the_output_of_its_command_to_the_hub() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let a = applier(&d, &["/sys", "--get", "echo 'sys: {level: 7}'"]);
    assert_eq!(out(&peer(&d, &["get", "/sys/level"])).trim(), "7");
    // the owner takes part in a change after it gave its data
    let o = peer(&d, &["merge", "/sys/level", "8"]);
    assert!(o.status.success(), "{}", err(&o));
    stop(a);
}

#[test]
fn ypeer_own_with_a_get_command_that_fails_keeps_the_path_closed() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    let a = applier(&d, &["/sys", "--get", "exit 3"]);
    assert_eq!(out(&peer(&d, &["get", "/sys/level"])).trim(), "");
    let o = peer(&d, &["merge", "/sys/level", "8"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("owner_lost"), "{}", err(&o));
    stop(a);
}

#[test]
fn ypeer_get_with_metadata_prints_the_times_and_the_owners() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    assert!(peer(&d, &["merge", "/svc", "{a: 1, b: 2}"])
        .status
        .success());
    let mut a = applier(&d, &["/svc"]);
    let plain = out(&peer(&d, &["get", "/svc"]));
    let with = out(&peer(&d, &["get", "/svc", "--metadata"]));
    // the content first, and then a second YAML document
    let (content, metadata) = with.split_once("---\n").expect(&with);
    assert_eq!(content, plain);
    let m = ydb::Node::from_yaml(metadata).unwrap();
    let year = m.at("/modified/0/time").and_then(|t| t.as_str()).unwrap();
    assert!(year.starts_with("20") && year.ends_with('Z'), "{metadata}");
    let text = |path: &str| m.at(path).and_then(|n| n.as_str().map(str::to_owned));
    assert_eq!(text("/modified/0/path").as_deref(), Some("/svc"));
    assert_eq!(text("/owners/0/path").as_deref(), Some("/svc"));
    assert_eq!(text("/owners/0/name").as_deref(), Some("ypeer"));
    assert_eq!(text("/owners/0/lost"), None);
    // a killed owner is lost
    a.kill().unwrap();
    a.wait().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    let lost = out(&peer(&d, &["get", "/svc", "--metadata"]));
    assert!(lost.contains("lost: true"), "{lost}");
    // nothing is there: an error as without the option, and the metadata is there
    let o = peer(&d, &["get", "/none", "--metadata"]);
    assert!(!o.status.success());
    assert!(err(&o).contains("nothing there"), "{}", err(&o));
}

#[test]
fn a_peer_gets_the_metadata_only_if_it_asks() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    let options = ydb::PeerOptions::new("reader");
    let mut p = ydb::Peer::connect(&d.sock(), options).unwrap();
    let clock = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let before = clock().unwrap().as_millis() as u64;
    p.edit("main", &[ydb::Edit::merge("/a", "{x: 1}")], false)
        .unwrap();
    let after = clock().unwrap().as_millis() as u64;
    assert_eq!(p.get("main", "/a").unwrap().metadata, None);
    let read = |p: &mut ydb::Peer, path: &str| {
        let content = p.get_metadata("main", path, ydb::Nodes::All, None);
        content.map(|c| c.metadata.unwrap())
    };
    let m = read(&mut p, "/a").unwrap();
    assert_eq!((m.modified.len(), m.owners.len()), (1, 0));
    let time = m.modified[0].time_ms.unwrap();
    assert!((before..=after).contains(&time), "{before} {time} {after}");
    assert_eq!(read(&mut p, "/none").unwrap(), ydb::NodeMetadata::default());
    assert!(read(&mut p, "/a/*").is_err());
}

const LEVEL: &str =
    "module t { namespace urn:t; prefix t; container sys { leaf level { type uint8; } } }";

#[test]
fn yhub_takes_its_settings_from_a_file() {
    let d = Dir::new();
    // the files that the configuration names are near it, not in the current directory
    std::fs::create_dir(d.path("yang")).unwrap();
    std::fs::write(d.path("yang/t.yang"), LEVEL).unwrap();
    let file = d.path("yhub.yaml");
    let text = format!(
        "listen: [{}]\nlease_default_ms: 2000\nschemas:\n  device: [yang/t.yang]\n\
         datastores:\n  running: {{schema: device}}\n  extra:\n  main:\n",
        d.sock()
    );
    std::fs::write(&file, text.replace("lease_default_ms", "lease_default")).unwrap();
    let start = |extra: &[&str]| {
        let c = Command::new(env!("CARGO_BIN_EXE_yhub"))
            .args(["--config", file.to_str().unwrap()])
            .args(extra)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_for(&d.path("hub.sock"));
        Hub(c)
    };
    let first = start(&[]);
    let t = out(&peer(&d, &["info"]));
    assert!(t.contains("running (schema device)"), "{t}");
    // the order of the file: the first datastore is the default of `ypeer`
    let names: Vec<_> = t
        .lines()
        .filter_map(|l| l.strip_prefix("datastore: "))
        .collect();
    assert_eq!(names, ["running (schema device)", "extra", "main"], "{t}");
    assert!(t.contains("lease_ms: 2000"), "{t}");
    let o = peer(&d, &["-D", "running", "merge", "/sys/level", "many"]);
    assert!(err(&o).contains("invalid"), "{}", err(&o));
    drop(first);
    std::fs::remove_file(d.path("hub.sock")).unwrap();
    // an option replaces the whole key of the file, and the other keys stay
    let _second = start(&["-D", "one", "-D", "two", "--lease-default", "3000"]);
    let t = out(&peer(&d, &["info"]));
    assert!(t.contains("datastore: one\n") && t.contains("datastore: two\n"));
    assert!(
        !t.contains("running") && t.contains("lease_ms: 3000"),
        "{t}"
    );
}

#[test]
fn yhub_refuses_a_file_that_is_not_a_configuration() {
    let d = Dir::new();
    let file = d.path("yhub.yaml");
    let run = |text: Option<&str>| {
        match text {
            Some(text) => std::fs::write(&file, text).unwrap(),
            None => std::fs::remove_file(&file).unwrap(),
        }
        let o = Command::new(env!("CARGO_BIN_EXE_yhub"))
            .args(["--config", file.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(!o.status.success(), "{text:?}");
        err(&o)
    };
    for (text, says) in [
        ("colour: red\n", "colour"),
        ("config: other.yaml\n", "config"),
        ("lease_min: soon\n", "lease_min"),
        ("lease_min: [1]\n", "lease_min"),
        ("listen: {a: b}\n", "listen"),
        ("daemon: perhaps\n", "daemon"),
        ("schemas: {device: []}\n", "device"),
        ("schemas: [a.yang]\n", "schemas"),
        ("datastores: {a: {colour: red}}\n", "colour"),
        ("datastores: {a: {schema: device}}\n", "device"),
        ("datastores: [a]\n", "datastores"),
        ("owners: {a: b}\n", "owners"),
        ("owners: [a]\n", "owners"),
        ("owners: [{group: a, datastore: main}]\n", "paths"),
        (
            "owners: [{group: a, datastore: main, paths: /a}]\n",
            "paths",
        ),
        (
            "owners: [{group: a, datastore: main, paths: [/a], colour: red}]\n",
            "colour",
        ),
        (
            "owners: [{group: a, datastore: none, paths: [/a]}]\n",
            "none",
        ),
        ("storage: [store]\n", "storage"),
        ("storage: {main: [store]}\n", "storage"),
        ("storage: {none: store}\n", "none"),
        ("ready_timeout: soon\n", "ready_timeout"),
        ("- listen\n", "yhub.yaml"),
        ("a: [\n", "yhub.yaml"),
    ] {
        let e = run(Some(text));
        assert!(e.contains(says) && e.contains("yhub:"), "{text}: {e}");
    }
    assert!(run(None).contains("yhub.yaml"));
}

#[test]
fn yhub_waits_for_the_owners_of_its_file() {
    let d = Dir::new();
    let file = d.path("yhub.yaml");
    let owners = "owners:\n  - {group: netd, datastore: main, paths: [/if, /vlan]}\n";
    std::fs::write(&file, format!("{owners}ready_timeout: 600000\n")).unwrap();
    let first = hub(&d, &["--config", file.to_str().unwrap()]);
    let o = peer(&d, &["merge", "/if/e0/mtu", "9000"]);
    assert!(err(&o).contains("owner_lost"), "{}", err(&o));
    let o = peer(&d, &["merge", "/ntp", "a"]);
    assert!(err(&o).contains("not_ready"), "{}", err(&o));
    assert!(err(&o).contains("`netd`"), "{}", err(&o));
    let mut own = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "--name", "netd", "own", "/if", "/vlan"])
        .args(["--get", "echo 'if: {e0: {mtu: 1500}}'"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while !peer(&d, &["merge", "/ntp", "a"]).status.success() {
        assert!(Instant::now() < end, "the hub is not ready");
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = peer(&d, &["merge", "/if/e0/mtu", "9000"]);
    assert!(o.status.success(), "{}", err(&o));
    let _ = own.kill();
    let _ = own.wait();
    drop(first);
    std::fs::remove_file(d.path("hub.sock")).unwrap();
    // the time ends the start
    let _second = hub(
        &d,
        &["--config", file.to_str().unwrap(), "--ready-timeout", "0"],
    );
    let end = Instant::now() + Duration::from_secs(10);
    while !peer(&d, &["merge", "/ntp", "a"]).status.success() {
        assert!(Instant::now() < end, "the hub is not ready");
        std::thread::sleep(Duration::from_millis(20));
    }
    let o = peer(&d, &["merge", "/if/e0/mtu", "9000"]);
    assert!(err(&o).contains("owner_lost"), "{}", err(&o));
}

#[test]
fn ypeer_storage_saves_a_datastore_and_puts_it_back() {
    let d = Dir::new();
    let conf = d.path("yhub.yaml");
    std::fs::write(&conf, "storage: {main: store}\n").unwrap();
    let file = d.path("main.yaml");
    let store = |stderr: Stdio| {
        Command::new(env!("CARGO_BIN_EXE_ypeer"))
            .args(["--addr", &d.sock(), "-D", "main", "storage"])
            .arg(&file)
            .stderr(stderr)
            .spawn()
            .unwrap()
    };
    let put = |path: &str, value: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        while !peer(&d, &["merge", path, value]).status.success() {
            assert!(Instant::now() < end, "the hub is not ready");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let first = hub(&d, &["--config", conf.to_str().unwrap()]);
    let o = peer(&d, &["merge", "/a", "1"]);
    assert!(err(&o).contains("`store`"), "{}", err(&o));
    let mut one = store(Stdio::null());
    put("/a", "1");
    // SIGTERM ends it well, and the last change is in the file
    // SAFETY: the process is a child of this test.
    unsafe { libc::kill(one.id() as libc::pid_t, libc::SIGTERM) };
    assert!(one.wait().unwrap().success());
    assert!(std::fs::read_to_string(&file).unwrap().contains("a: 1"));
    drop(first);
    std::fs::remove_file(d.path("hub.sock")).unwrap();
    let _second = hub(&d, &["--config", conf.to_str().unwrap()]);
    let mut two = store(Stdio::null());
    put("/b", "2");
    let end = Instant::now() + Duration::from_secs(10);
    while out(&peer(&d, &["get", "/a"])).trim() != "1" {
        assert!(Instant::now() < end, "`/a` did not come back");
        std::thread::sleep(Duration::from_millis(20));
    }
    // a second storage peer cannot use the file
    let o = store(Stdio::piped()).wait_with_output().unwrap();
    assert!(
        !o.status.success() && err(&o).contains("in use"),
        "{}",
        err(&o)
    );
    let _ = two.kill();
    let _ = two.wait();
    std::fs::write(&file, "a: b\n").unwrap();
    let o = peer(&d, &["storage", file.to_str().unwrap()]);
    assert!(
        !o.status.success() && err(&o).contains("main.yaml"),
        "{}",
        err(&o)
    );
    let o = peer(&d, &["storage"]);
    assert!(err(&o).contains("FILE"), "{}", err(&o));
}

#[test]
fn ypeer_refuses_the_former_command_names_find_and_store() {
    let d = Dir::new();
    let _h = hub(&d, &[]);
    for old in ["find", "store"] {
        let o = peer(&d, &[old, "x"]);
        assert!(!o.status.success(), "{old}");
        assert!(err(&o).contains("unknown command"), "{}", err(&o));
    }
}

#[test]
fn ypeer_fails_when_the_hub_does_not_take_its_push() {
    let d = Dir::new();
    let _h = apply_hub(&d);
    // this owner needs a second for each change
    let a = applier(&d, &["/sys", "--apply", "cat > /dev/null; sleep 1"]);
    let client = Command::new(env!("CARGO_BIN_EXE_ypeer"))
        .args(["--addr", &d.sock(), "merge", "/sys/level", "5"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // The owners apply the change of the client now. The hub does not take this push, and
    // it cannot ask later: the command ends its registration.
    let o = peer(&d, &["--owner", "merge", "/sys/level", "7"]);
    assert!(!o.status.success(), "{}", err(&o));
    assert!(err(&o).contains("in_use"), "{}", err(&o));
    stop(client);
    stop(a);
    // without a change in work, the same push is taken
    let d = Dir::new();
    let _h = apply_hub(&d);
    let o = peer(&d, &["--owner", "merge", "/sys/level", "7"]);
    assert!(o.status.success(), "{}", err(&o));
    assert_eq!(out(&peer(&d, &["get", "/sys/level"])).trim(), "7");
}
