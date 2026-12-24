//! The C ABI, used from C programs against a real hub (docs/ffi-design.md).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use ydb::{DatastoreSpec, HubOptions, HubServer, SchemaSpec};

const MODULE: &str = "module s { namespace \"urn:s\"; prefix s;
  container sys { leaf host { type string; } leaf note { type string; } } }";

static N: AtomicUsize = AtomicUsize::new(0);

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start() -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        Hub::at(&format!("ydbx-test-{}-{n}", std::process::id()))
    }

    /// A hub at the abstract unix socket `id`.
    fn at(id: &str) -> Hub {
        Hub::with(id, true)
    }

    /// A hub at the address of `id`. Without `shared`, it has no datastore `shared`.
    fn with(id: &str, shared: bool) -> Hub {
        let dir = std::env::temp_dir().join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.yang");
        std::fs::write(&file, MODULE).unwrap();
        let config = |name: &str, commit_to: Option<&str>| DatastoreSpec {
            schema: Some("s".into()),
            content: Some("config".into()),
            commit_to: commit_to.map(str::to_owned),
            ..DatastoreSpec::new(name)
        };
        let mut server = HubServer::new(HubOptions {
            schemas: vec![SchemaSpec {
                name: "s".into(),
                files: vec![file],
                search: vec![],
            }],
            datastores: [
                Some(DatastoreSpec::new("main")),
                shared.then(|| DatastoreSpec::new("shared")),
                Some(config("running", None)),
                Some(config("candidate", Some("running"))),
            ]
            .into_iter()
            .flatten()
            .collect(),
            // a test starts the hub again and needs an owner registration that waits at once
            ..HubOptions::default()
        })
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let addr = format!("unix-abstract://{id}");
        server.listen(&addr).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let thread = std::thread::spawn(move || server.run(&s2).unwrap());
        Hub {
            addr,
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Where Cargo put `libydbx`. An old layout has it beside this test. The new one has a
/// directory for each unit of the package: `build/ydbx/HASH/out`.
fn lib_dir() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let here = exe.parent().unwrap();
    if here.join("libydbx.so").exists() {
        return here.to_owned();
    }
    let units = here.parent().and_then(Path::parent).unwrap();
    std::fs::read_dir(units)
        .unwrap()
        .filter_map(|unit| {
            let dir = unit.ok()?.path().join("out");
            let built = dir.join("libydbx.so").metadata().ok()?.modified().ok()?;
            Some((built, dir))
        })
        .max()
        .expect("libydbx.so")
        .1
}

/// Compile `DIR/NAME.c` and link it with the shared or the static library.
fn compile(dir: &str, name: &str, static_lib: bool) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let libs = lib_dir();
    let n = N.fetch_add(1, Ordering::SeqCst);
    let out = std::env::temp_dir().join(format!("ydbx-{name}-{}-{n}", std::process::id()));
    let mut cc = Command::new(std::env::var("CC").unwrap_or_else(|_| "cc".into()));
    cc.args([
        "-std=c11",
        "-D_DEFAULT_SOURCE",
        "-Wall",
        "-Wextra",
        "-Werror",
    ])
    .arg("-I")
    .arg(root.join("include"))
    .arg("-o")
    .arg(&out)
    .arg(root.join(format!("{dir}/{name}.c")));
    if static_lib {
        cc.arg(libs.join("libydbx.a"))
            .args(["-lpthread", "-ldl", "-lm"]);
    } else {
        cc.arg(libs.join("libydbx.so"))
            .arg(format!("-Wl,-rpath,{}", libs.display()))
            .arg("-lpthread");
    }
    let done = cc.output().expect("a C compiler");
    assert!(
        done.status.success(),
        "{}",
        String::from_utf8_lossy(&done.stderr)
    );
    out
}

fn run(name: &str) {
    let program = compile("tests/c", name, false);
    let hub = Hub::start();
    let done = Command::new(&program).arg(&hub.addr).output().unwrap();
    std::fs::remove_file(program).unwrap();
    assert!(
        done.status.success(),
        "{:?}: {}",
        done.status,
        String::from_utf8_lossy(&done.stderr)
    );
}

#[test]
fn a_c_program_reads_and_changes_data() {
    run("data");
}

#[test]
fn a_c_program_registers_as_a_subscriber_and_as_an_owner() {
    run("register");
}

#[test]
fn a_c_program_gets_events_and_answers_calls() {
    run("events");
}

#[test]
fn a_c_program_sends_requests_that_do_not_block() {
    run("nonblocking");
}

#[test]
fn a_c_program_provides_fresh_data_on_get() {
    run("refresh");
}

#[test]
fn a_c_program_examines_and_applies_changes() {
    run("apply");
}

#[test]
fn a_c_program_gives_its_data_with_load() {
    run("load");
}

#[test]
fn a_c_program_gets_its_events_in_callbacks() {
    run("callbacks");
}

#[test]
fn a_c_program_keeps_and_reads_local_data() {
    run("local");
}

#[test]
fn each_function_of_the_c_library_refuses_what_it_cannot_use() {
    run("failures");
}

#[test]
fn a_write_to_a_gone_hub_does_not_end_a_c_program() {
    for static_lib in [false, true] {
        let program = compile("tests/c", "gone", static_lib);
        let hub = Hub::start();
        let mut child = Command::new(&program)
            .arg(&hub.addr)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut ready = String::new();
        BufReader::new(child.stdout.as_mut().unwrap())
            .read_line(&mut ready)
            .unwrap();
        assert_eq!(ready, "ready\n");
        drop(hub);
        child.stdin.take().unwrap().write_all(b"g").unwrap();
        let done = child.wait_with_output().unwrap();
        std::fs::remove_file(program).unwrap();
        assert!(
            done.status.success(),
            "static {static_lib}: {:?}: {}",
            done.status,
            String::from_utf8_lossy(&done.stderr)
        );
    }
}

#[test]
fn a_c_program_connects_again_and_keeps_its_data() {
    let program = compile("tests/c", "reconnect", false);
    let id = format!("ydbx-test-again-{}", std::process::id());
    let hub = Hub::at(&id);
    let mut child = Command::new(&program)
        .arg(&hub.addr)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = BufReader::new(child.stdout.take().unwrap());
    let mut go = child.stdin.take().unwrap();
    let mut step = |name: &str| {
        let mut line = String::new();
        said.read_line(&mut line).unwrap();
        (line == name).then_some(()).ok_or(line)
    };
    let mut hubs = vec![hub];
    let done = step("ready\n").and_then(|()| {
        hubs.clear();
        go.write_all(b"g").unwrap();
        go.flush().unwrap();
        step("lost\n")
    });
    if done.is_ok() {
        // the new hub has no datastore `shared`, so one registration is not restored
        hubs.push(Hub::with(&id, false));
        go.write_all(b"g").unwrap();
        go.flush().unwrap();
    }
    drop(go);
    let ended = child.wait_with_output().unwrap();
    std::fs::remove_file(program).unwrap();
    assert!(
        done.is_ok() && ended.status.success(),
        "{done:?} {:?}: {}",
        ended.status,
        String::from_utf8_lossy(&ended.stderr)
    );
}

#[test]
fn the_examples_work_together() {
    let provider = compile("examples", "provider", false);
    let consumer = compile("examples", "consumer", false);
    let hub = Hub::start();
    let mut serving = Command::new(&provider)
        .arg(&hub.addr)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(serving.stdout.as_mut().unwrap())
        .read_line(&mut ready)
        .unwrap();
    assert_eq!(ready, "ready\n");
    let done = Command::new(&consumer).arg(&hub.addr).output().unwrap();
    let out = String::from_utf8_lossy(&done.stdout).into_owned();
    // a provider that has no hub ends with a failure
    drop(hub);
    let ended = serving.wait().unwrap();
    for program in [provider, consumer] {
        std::fs::remove_file(program).unwrap();
    }
    assert!(done.status.success(), "{:?}: {done:?}", done.status);
    for line in ["level before: 1", "reply: done", "change: /demo/level = 5"] {
        assert!(out.lines().any(|l| l == line), "no `{line}` in {out}");
    }
    assert_eq!(ended.code(), Some(1));
}

#[test]
fn the_thread_loop_example_serves_two_peers_with_callbacks() {
    let program = compile("examples", "thread_loop", false);
    let hub = Hub::start();
    let done = Command::new(&program).arg(&hub.addr).output().unwrap();
    drop(hub);
    // without a hub it fails, and does not wait
    let alone = Command::new(&program)
        .arg("unix-abstract://ydbx-no-hub")
        .output()
        .unwrap();
    std::fs::remove_file(program).unwrap();
    assert!(done.status.success(), "{:?}: {done:?}", done.status);
    assert_eq!(
        String::from_utf8_lossy(&done.stdout),
        "change: /demo/level = 5\nreply: done\nstats: rx: 42\n"
    );
    assert_eq!(alone.status.code(), Some(1));
}

#[test]
fn the_epoll_example_works_with_the_provider() {
    let provider = compile("examples", "provider", false);
    let consumer = compile("examples", "event_loop", false);
    let hub = Hub::start();
    let mut serving = Command::new(&provider)
        .arg(&hub.addr)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = String::new();
    BufReader::new(serving.stdout.as_mut().unwrap())
        .read_line(&mut ready)
        .unwrap();
    let done = Command::new(&consumer).arg(&hub.addr).output().unwrap();
    drop(hub);
    serving.wait().unwrap();
    // without a hub it fails, and does not wait
    let alone = Command::new(&consumer)
        .arg("unix-abstract://ydbx-no-hub")
        .output()
        .unwrap();
    for program in [provider, consumer] {
        std::fs::remove_file(program).unwrap();
    }
    assert!(done.status.success(), "{:?}: {done:?}", done.status);
    assert_eq!(
        String::from_utf8_lossy(&done.stdout),
        "level before: 1\nreply: done\nchange: /demo/level = 5\n"
    );
    assert_eq!(alone.status.code(), Some(1));
}

#[test]
fn an_example_without_a_hub_fails_with_a_message() {
    let consumer = compile("examples", "consumer", false);
    let done = Command::new(&consumer)
        .arg("unix-abstract://ydbx-no-hub")
        .output()
        .unwrap();
    std::fs::remove_file(consumer).unwrap();
    assert_eq!(done.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&done.stderr).starts_with("connect: "));
}
