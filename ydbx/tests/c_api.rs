//! The C ABI, used from C programs against a real hub (docs/ffi-design.md).

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use ydb::{DatastoreSpec, HubOptions, HubServer, SchemaSpec};

const MODULE: &str = "module s { namespace \"urn:s\"; prefix s;
  container sys { leaf host { type string; } } }";

static N: AtomicUsize = AtomicUsize::new(0);

struct Hub {
    addr: String,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Hub {
    fn start() -> Hub {
        let n = N.fetch_add(1, Ordering::SeqCst);
        let id = format!("ydbx-test-{}-{n}", std::process::id());
        let dir = std::env::temp_dir().join(&id);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("s.yang");
        std::fs::write(&file, MODULE).unwrap();
        let config = |name: &str, commit_to: Option<&str>| DatastoreSpec {
            schema: Some("s".into()),
            content: Some("config".into()),
            commit_to: commit_to.map(str::to_owned),
            ..DatastoreSpec::any(name)
        };
        let mut server = HubServer::new(HubOptions {
            schemas: vec![SchemaSpec {
                name: "s".into(),
                files: vec![file],
                search: vec![],
            }],
            datastores: vec![
                DatastoreSpec::owner("main"),
                DatastoreSpec::any("shared"),
                config("running", None),
                config("candidate", Some("running")),
            ],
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

/// Compile `tests/c/NAME.c` and link it with the shared or the static library.
fn compile(name: &str, static_lib: bool) -> PathBuf {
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
    .arg(root.join(format!("tests/c/{name}.c")));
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
    let program = compile(name, false);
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
fn a_c_program_gets_events_and_answers_calls() {
    run("events");
}

#[test]
fn each_function_of_the_c_library_refuses_what_it_cannot_use() {
    run("failures");
}

#[test]
fn a_write_to_a_gone_hub_does_not_end_a_c_program() {
    for static_lib in [false, true] {
        let program = compile("gone", static_lib);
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
