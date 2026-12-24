//! `ypeer`: use a hub from the command line.

use std::collections::VecDeque;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ydb::{
    DatastoreInfo, DeltaOp, Edit, EditOptions, Handle, Incoming, IncomingCall, IncomingChange,
    OnLost, Peer, PeerOptions, Registration,
};

const USAGE: &str = "\
usage: ypeer [options] COMMAND [ARGS]

commands:
  info                       print this peer's id, the hub id and the datastores
  find [NAME]                list the peers (all, or those called NAME)
  get PATH                   print the content at PATH
  merge PATH YAML            merge YAML at PATH
  delete PATH                delete what is at PATH; an error if nothing is
  remove PATH                like delete, but no error if nothing is there
  event PATH YAML            own PATH and send an event
  watch PATTERN              print changes under PATTERN (* one segment, ** any);
                             `(more)` marks a part of a change that is not the last
  serve PATH...              own each PATH and answer its calls with the YAML of
                             --reply (default: the payload of the call). A PATH
                             can have `[key=*]` or `*`
  provide PATH COMMAND       own PATH. When a peer reads it, run COMMAND with `sh -c`.
                             Its output (YAML) replaces the data at PATH. No output
                             removes the data
  apply PATH COMMAND         own PATH. Before a change of another peer
                             at PATH gets into the datastore, run COMMAND with `sh -c`.
                             Its input is YAML: the list of differences, each with
                             `op` (created, modified, deleted), `path`, `old` and
                             `new`. An entry is a leaf, a value of a leaf-list, an
                             entry of a list or a container with presence.
                             Status 0 accepts the change. Another status refuses it
                             with the first line of stderr. To take a change back,
                             COMMAND runs again with the list the other way.
                             PATH can be more than one, and it can have `[key=*]`
                             or `*`. The input has only the nodes below a PATH
  lock                       lock the datastore until this program stops
  commit, discard, validate  work with a datastore, for example -D candidate commit
  call PATH [YAML]           ask the owner of PATH to do something, print the answer

options:
  -a, --addr ADDR            hub address (default: $YDB_HUB or unix-abstract://yhub)
  -D, --datastore NAME       datastore of the hub (default: the first datastore of the hub)
  -n, --name NAME            name of this peer (default ypeer)
  -p, --priority N           priority of the owner (default 0)
      --owner                merge, delete, remove: own PATH first. Only its owner
                             writes a state node
      --group NAME           the group of the owner. One path has the owners of one
                             group only
      --on-lost remove|stale|keep
                             what happens to the data when this peer is lost
                             (merge: default keep; serve: default stale)
      --no-initial           watch: do not print the current content first
      --content all|config|state
                             get: the kind of the nodes (default all). config and
                             state need a datastore with a schema
  -c, --count N              watch, serve, provide, apply: stop after N messages
  -T, --timeout MS           call, get: time out (default 5000). get: the longest
                             time that the hub waits for fresh data. merge, delete,
                             remove, commit: the time that the owners have to apply
                             the change (default: the time of the hub)
      --check COMMAND        apply: run COMMAND first, for all the owners. It says if
                             the change is good, and it changes nothing
      --reply YAML           serve: the answer to each call
      --load COMMAND         serve, provide, apply: when the hub asks for the data of
                             the owner, run COMMAND. Its output (YAML, one tree from
                             the root) is the data at the paths. No output is no
                             data. Until it ends with status 0, no other peer
                             changes the paths. Without the option, serve and apply
                             give the data that the hub has, and provide gives none
      --refresh MS           provide: run COMMAND at most once in this time (default 1000)
      --max-frame BYTES      largest message (default 16777216, at most 33554432)
  -h, --help";

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ypeer: {e}");
            if let Some(e) = e.downcast_ref::<ydb::Error>() {
                if let Some(tag) = e.error_app_tag() {
                    eprintln!("ypeer: error-app-tag {tag}");
                }
            }
            ExitCode::FAILURE
        }
    }
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn install_signals() {
    // SAFETY: the handler only stores into an atomic.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
}

struct Opts {
    addr: String,
    datastore: Option<String>,
    name: String,
    priority: i64,
    owner: bool,
    group: Option<String>,
    on_lost: Option<String>,
    initial: bool,
    content: ydb::Nodes,
    count: Option<usize>,
    timeout: Option<u64>,
    check: Option<String>,
    load: Option<String>,
    reply: Option<String>,
    refresh: u64,
    max_frame: Option<usize>,
}

/// The datastore for a command: the one that the user named, or the first one of the hub.
fn pick_datastore(wanted: Option<&str>, hub: &[DatastoreInfo]) -> Result<String, String> {
    let names = || {
        hub.iter()
            .map(|d| d.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    match wanted {
        Some(w) if hub.iter().any(|d| d.name == w) => Ok(w.to_owned()),
        Some(w) => Err(format!(
            "the hub has no datastore `{w}` (it has: {})",
            names()
        )),
        None => hub
            .first()
            .map(|d| d.name.clone())
            .ok_or_else(|| "the hub has no datastore".to_owned()),
    }
}

fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut o = Opts {
        addr: std::env::var("YDB_HUB").unwrap_or_else(|_| "unix-abstract://yhub".into()),
        datastore: None,
        name: "ypeer".into(),
        priority: 0,
        owner: false,
        group: None,
        on_lost: None,
        initial: true,
        content: ydb::Nodes::All,
        count: None,
        timeout: None,
        check: None,
        load: None,
        reply: None,
        refresh: 1000,
        max_frame: None,
    };
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "-a" | "--addr" => o.addr = val()?,
            "-D" | "--datastore" => o.datastore = Some(val()?),
            "-n" | "--name" => o.name = val()?,
            "--owner" => o.owner = true,
            "--group" => o.group = Some(val()?),
            "-p" | "--priority" => {
                o.priority = val()?.parse().map_err(|_| "priority must be a number")?
            }
            "--on-lost" => o.on_lost = Some(val()?),
            "--no-initial" => o.initial = false,
            "--content" => {
                o.content = match val()?.as_str() {
                    "all" => ydb::Nodes::All,
                    "config" => ydb::Nodes::Config,
                    "state" => ydb::Nodes::State,
                    other => {
                        return Err(format!("content is all, config or state, not `{other}`").into())
                    }
                }
            }
            "-c" | "--count" => {
                o.count = Some(val()?.parse().map_err(|_| "count must be a number")?)
            }
            "--max-frame" => {
                o.max_frame = Some(val()?.parse().map_err(|_| "max-frame must be a number")?)
            }
            "-T" | "--timeout" => {
                o.timeout = Some(val()?.parse().map_err(|_| "timeout must be a number")?)
            }
            "--check" => o.check = Some(val()?),
            "--load" => o.load = Some(val()?),
            "--reply" => o.reply = Some(val()?),
            "--refresh" => o.refresh = val()?.parse().map_err(|_| "refresh must be a number")?,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            s if s.starts_with('-')
                && s.len() > 1
                && !s.starts_with("--")
                && s.chars().nth(1).is_some_and(|c| c.is_alphabetic()) =>
            {
                return Err(format!("unknown option {s}\n{USAGE}").into())
            }
            _ => rest.push(a),
        }
    }
    let Some((cmd, args)) = rest.split_first() else {
        return Err(format!("no command\n{USAGE}").into());
    };
    let arg = |i: usize, what: &str| -> Result<&str, String> {
        args.get(i)
            .map(String::as_str)
            .ok_or_else(|| format!("{cmd} needs {what}"))
    };
    install_signals();
    let mut options = PeerOptions::new(&o.name);
    if let Some(n) = o.max_frame {
        options.max_frame = n;
    }
    let mut p = Peer::connect(&o.addr, options)?;
    let inst = if matches!(cmd.as_str(), "info" | "find") {
        String::new()
    } else {
        pick_datastore(o.datastore.as_deref(), p.datastores())?
    };
    // with `--owner`, a write registers the peer as the owner of the path first
    let owned = o.owner;
    // `ypeer` passes the data on and keeps no copy of it (docs/local-data-design.md)
    let owner = |priority: i64| Registration {
        group: o.group.clone(),
        local: false,
        ..Registration::owner(priority)
    };
    // the time of a `call` and of a `get`
    let wait = Duration::from_millis(o.timeout.unwrap_or(5000));
    // the time that the owners have for a change
    let limit = EditOptions {
        timeout: o.timeout.map(Duration::from_millis),
        ..EditOptions::default()
    };
    match cmd.as_str() {
        "info" => {
            println!("peer: {}", p.id());
            println!("hub: {}", p.hub_id());
            for d in p.datastores() {
                let mut settings = Vec::new();
                if let Some(s) = &d.schema {
                    settings.push(format!("schema {s}"));
                }
                if d.content != "all" {
                    settings.push(format!("content {}", d.content));
                }
                if d.message_defaults != "keep" {
                    settings.push(format!("message defaults {}", d.message_defaults));
                }
                if let Some(c) = &d.commit_to {
                    settings.push(format!("commit to {c}"));
                }
                if let Some(c) = &d.config_from {
                    settings.push(format!("config from {c}"));
                }
                match settings.is_empty() {
                    true => println!("datastore: {}", d.name),
                    false => println!("datastore: {} ({})", d.name, settings.join(", ")),
                }
            }
            println!("lease_ms: {}", p.lease().as_millis());
        }
        "find" => {
            for s in p.list_peers(args.first().map(String::as_str))? {
                let info: Vec<String> = s.info.iter().map(|(k, v)| format!("{k}={v}")).collect();
                println!("{}\t{}\t{}\t{}", s.id, s.name, s.transport, info.join(" "));
                // one line for each registration: number, datastore, roles, handles,
                // priority, paths
                for r in &s.registrations {
                    let mut roles = Vec::new();
                    roles.extend(r.subscriber.then_some("subscriber"));
                    roles.extend(r.owner.then_some("owner"));
                    let handles: Vec<&str> = r.handles.iter().map(handle_name).collect();
                    println!(
                        "\t{}\t{}\t{}\t{}\t{}\t{}",
                        r.reg,
                        r.datastore,
                        roles.join(","),
                        handles.join(","),
                        r.priority,
                        r.paths.join(" ")
                    );
                }
            }
        }
        "get" => {
            let c = p.get_nodes(&inst, arg(0, "PATH")?, o.content, Some(wait))?;
            for path in &c.stale {
                eprintln!("ypeer: stale: {path}");
            }
            for path in &c.unrefreshed {
                eprintln!("ypeer: unrefreshed: {path}");
            }
            match c.yaml {
                Some(y) => print!("{y}"),
                None => return Err("nothing there".into()),
            }
        }
        "merge" => {
            let (path, yaml) = (arg(0, "PATH")?, arg(1, "YAML")?);
            let keep = Registration {
                on_lost: o.on_lost.as_deref().unwrap_or("keep").parse()?,
                ..owner(o.priority)
            };
            let reg = match owned {
                true => Some(p.register(&inst, path, keep)?),
                false => None,
            };
            p.edit_with(&inst, &[Edit::merge(path, yaml)], &limit)?;
            // An owner that goes without `unregister` is lost, and its path stays closed
            // for the other peers (docs/owner-load-design.md).
            if let Some(reg) = reg {
                p.unregister(reg)?;
            }
        }
        "delete" | "remove" => {
            let path = arg(0, "PATH")?;
            let keep = Registration {
                on_lost: OnLost::Keep,
                ..owner(o.priority)
            };
            let reg = match owned {
                true => Some(p.register(&inst, path, keep)?),
                false => None,
            };
            let edit = match cmd.as_str() {
                "delete" => Edit::delete(path),
                _ => Edit::remove(path),
            };
            p.edit_with(&inst, &[edit], &limit)?;
            if let Some(reg) = reg {
                p.unregister(reg)?;
            }
        }
        "event" => {
            let (path, yaml) = (arg(0, "PATH")?, arg(1, "YAML")?);
            let keep = Registration {
                on_lost: OnLost::Keep,
                ..owner(o.priority)
            };
            let reg = p.register(&inst, path, keep)?;
            p.event(&inst, path, yaml)?;
            p.unregister(reg)?;
        }
        "lock" => {
            p.lock(&inst)?;
            println!("locked {inst}");
            // poll, so that the hub does not drop the peer and free the lock
            while !STOP.load(Ordering::SeqCst) {
                p.poll(Duration::from_millis(200))?;
            }
            p.unlock(&inst)?;
        }
        "commit" => match limit.timeout {
            Some(t) => p.commit_within(&inst, t)?,
            None => p.commit(&inst)?,
        },
        "discard" => p.discard(&inst)?,
        "validate" => p.validate(&inst)?,
        "watch" => {
            let sub = p.register(
                &inst,
                arg(0, "PATTERN")?,
                Registration {
                    initial: o.initial,
                    // the command prints the changes and reads no data from the peer
                    local: false,
                    ..Registration::subscriber()
                },
            )?;
            let mut n = 0usize;
            while !STOP.load(Ordering::SeqCst) && o.count.is_none_or(|c| n < c) {
                for i in p.poll(Duration::from_millis(200))? {
                    n += 1;
                    match i {
                        // a part of a large change: the next part comes after it
                        Incoming::Change {
                            path,
                            yaml: Some(y),
                            more: true,
                            ..
                        } => println!("change {path} (more)\n{y}"),
                        Incoming::Change {
                            path,
                            yaml: Some(y),
                            ..
                        } => println!("change {path}\n{y}"),
                        Incoming::Change {
                            path, yaml: None, ..
                        } => println!("delete {path}"),
                        Incoming::Event { path, yaml, .. } => {
                            println!("event {path}\n{}", yaml.unwrap_or_default())
                        }
                        Incoming::Stale { path, .. } => println!("stale {path}"),
                        Incoming::Synced { .. } => println!("synced"),
                        Incoming::Error { code, message } => println!("error {code}: {message}"),
                        _ => {}
                    }
                }
            }
            p.unregister(sub)?;
        }
        "serve" => {
            // each argument is a path, and the reply is an option
            let path = arg(0, "PATH")?;
            if let Some(text) = args.iter().find(|a| !a.starts_with('/')) {
                let m = format!("`{text}` is not a PATH. The reply goes in --reply YAML");
                return Err(m.into());
            }
            let reply = o.reply.clone();
            p.register(
                &inst,
                path,
                Registration {
                    handles: vec![Handle::Call],
                    more_paths: args[1..].to_vec(),
                    on_lost: o.on_lost.as_deref().unwrap_or("stale").parse()?,
                    ..owner(o.priority)
                },
            )?;
            let mut n = 0usize;
            // the requests that arrived while a command ran
            let mut queue = VecDeque::new();
            let duty = Duty {
                datastore: &inst,
                load: Some(o.load.as_deref().map_or(Load::Hub, Load::Command)),
                accept: true,
            };
            while !STOP.load(Ordering::SeqCst) && o.count.is_none_or(|c| n < c) {
                if queue.is_empty() {
                    queue.extend(p.poll(Duration::from_millis(200))?);
                }
                let Some(i) = queue.pop_front() else {
                    continue;
                };
                if duty.done(&mut p, &i, &mut queue)? {
                    continue;
                }
                if let Incoming::Call(r) = i {
                    n += 1;
                    println!("call {} {} from {}", r.id, r.path, r.from);
                    let answer = reply.clone().or_else(|| r.payload.clone());
                    p.respond(&r, answer.as_deref())?;
                }
            }
        }
        "provide" => {
            let (path, command) = (arg(0, "PATH")?, arg(1, "COMMAND")?);
            // the output of COMMAND is the data of one path
            if args.len() > 2 {
                return Err("provide has one PATH and one COMMAND".into());
            }
            p.register(
                &inst,
                path,
                Registration {
                    handles: vec![Handle::Refresh],
                    refresh: Some(Duration::from_millis(o.refresh)),
                    on_lost: o.on_lost.as_deref().unwrap_or("stale").parse()?,
                    ..owner(o.priority)
                },
            )?;
            let mut n = 0usize;
            // the refreshes that arrived while a command ran
            let mut queue = VecDeque::new();
            // The data of this owner comes from COMMAND at each read. So it gives no data
            // at a `load`, if no `--load` command gives it.
            let duty = Duty {
                datastore: &inst,
                load: o.load.as_deref().map(Load::Command),
                accept: true,
            };
            while !STOP.load(Ordering::SeqCst) && o.count.is_none_or(|c| n < c) {
                if queue.is_empty() {
                    let mut others = VecDeque::from(p.poll(Duration::from_millis(200))?);
                    while let Some(i) = others.pop_front() {
                        if duty.done(&mut p, &i, &mut others)? {
                            continue;
                        }
                        if let Incoming::Refresh(r) = i {
                            queue.push_back(r);
                        }
                    }
                }
                if let Some(r) = queue.pop_front() {
                    n += 1;
                    println!("refresh {}", r.path);
                    provide_once(&mut p, &inst, path, command, &r, &mut queue)?;
                }
            }
        }
        "apply" => {
            // the last argument is the command, and each one before it is a path
            let (path, _) = (arg(0, "PATH")?, arg(1, "COMMAND")?);
            let command = args[args.len() - 1].as_str();
            let more_paths = args[1..args.len() - 1].to_vec();
            let mut handles = Vec::new();
            handles.extend(o.check.is_some().then_some(Handle::Check));
            p.register(
                &inst,
                path,
                Registration {
                    handles,
                    more_paths,
                    ..owner(o.priority)
                },
            )?;
            let mut n = 0usize;
            // the requests that arrived while a command ran
            let mut queue = VecDeque::new();
            let duty = Duty {
                datastore: &inst,
                load: Some(o.load.as_deref().map_or(Load::Hub, Load::Command)),
                accept: false,
            };
            while !STOP.load(Ordering::SeqCst) && o.count.is_none_or(|c| n < c) {
                if queue.is_empty() {
                    queue.extend(p.poll(Duration::from_millis(200))?);
                }
                let Some(i) = queue.pop_front() else {
                    continue;
                };
                if duty.done(&mut p, &i, &mut queue)? {
                    continue;
                }
                let (check, change) = match i {
                    Incoming::Check(c) => (true, c),
                    Incoming::Apply(c) => (false, c),
                    _ => continue,
                };
                n += 1;
                println!("{}", if check { "check" } else { "apply" });
                let command = match check {
                    true => o.check.as_deref().unwrap_or("true"),
                    false => command,
                };
                apply_once(&mut p, command, &change, &mut queue)?;
            }
        }
        "call" => {
            let a = p.call(
                &inst,
                arg(0, "PATH")?,
                args.get(1).map(String::as_str),
                wait,
            )?;
            if let Some(y) = a {
                print!("{y}");
            }
        }
        other => return Err(format!("unknown command {other}\n{USAGE}").into()),
    }
    Ok(())
}

/// The differences of a change as YAML: a list of mappings with `op`, `path`, `old` and
/// `new`. A value that is missing has no line.
fn changes_yaml(change: &IncomingChange) -> String {
    let mut text = String::new();
    // A scalar of one line goes after its name. A value with members goes below it:
    // `new: name: a` in one line is not YAML.
    let value = |text: &mut String, name: &str, yaml: &Option<String>| {
        let Some(yaml) = yaml else {
            return;
        };
        let yaml = yaml.trim_end();
        let scalar = ydb::Node::from_yaml(yaml).is_ok_and(|n| n.is_scalar());
        if scalar && !yaml.contains('\n') {
            return text.push_str(&format!("  {name}: {yaml}\n"));
        }
        text.push_str(&format!("  {name}:\n"));
        for line in yaml.lines().filter(|l| !l.trim().is_empty()) {
            text.push_str(&format!("    {line}\n"));
        }
    };
    for c in &change.changes {
        let path = c.path.replace('\\', "\\\\").replace('"', "\\\"");
        let op = match c.op {
            DeltaOp::Created => "created",
            DeltaOp::Modified => "modified",
            DeltaOp::Deleted => "deleted",
        };
        text.push_str(&format!("- op: {op}\n  path: \"{path}\"\n"));
        value(&mut text, "old", &c.old);
        value(&mut text, "new", &c.new);
    }
    text
}

/// Wait for `child`, which runs for the request `r`. While it runs, the peer serves its
/// connection, so it keeps its lease, and `other` gets each event that is not the cancel
/// of `r`. The command stops at the time-out of the request, at its cancel and at SIGTERM.
/// The result is the status of the command, and `None` if it was stopped. The second value
/// says if the hub cancelled the request.
fn wait_child(
    p: &mut Peer,
    child: &mut std::process::Child,
    r: &IncomingCall,
    mut other: impl FnMut(Incoming),
) -> Result<(Option<std::process::ExitStatus>, bool), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_millis(r.timeout_ms);
    let mut cancelled = false;
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        if cancelled || STOP.load(Ordering::SeqCst) || Instant::now() >= deadline {
            break None;
        }
        for i in p.poll(Duration::from_millis(20))? {
            match i {
                Incoming::Cancelled { from, id } if from == r.from && id == r.id => {
                    cancelled = true
                }
                i => other(i),
            }
        }
    };
    if status.is_none() {
        let pid = libc::pid_t::try_from(child.id())?;
        // SAFETY: the process group of the command, which `process_group(0)` made
        unsafe { libc::kill(-pid, libc::SIGKILL) };
        let _ = child.wait();
    }
    Ok((status, cancelled))
}

/// Run `command` for `change` with the entries as YAML on its input, then answer. Status
/// 0 answers `ok`. Another status answers `invalid` with the first line that the command
/// wrote to stderr. The requests that arrive while the command runs go to `queue`.
fn apply_once(
    p: &mut Peer,
    command: &str,
    change: &IncomingChange,
    queue: &mut VecDeque<Incoming>,
) -> Result<(), Box<dyn std::error::Error>> {
    let r = &change.request;
    let mut run = Command::new("sh");
    run.args(["-c", command])
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .process_group(0); // to stop the command with its children
    let mut child = match run.spawn() {
        Ok(c) => c,
        Err(e) => {
            let m = format!("the command did not start: {e}");
            eprintln!("ypeer: {m}");
            return Ok(p.respond_error(r, "invalid", &m)?);
        }
    };
    // threads write the input and read the errors, so a large text does not stop the command
    let mut stdin = child.stdin.take().ok_or("no input of the command")?;
    let input = changes_yaml(change);
    let writer = std::thread::spawn(move || {
        let _ = std::io::Write::write_all(&mut stdin, input.as_bytes());
    });
    let mut stderr = child.stderr.take().ok_or("no errors of the command")?;
    let said = Arc::new(Mutex::new(Vec::new()));
    let reader = {
        let said = said.clone();
        std::thread::spawn(move || {
            let mut part = [0u8; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut part) {
                said.lock().unwrap().extend_from_slice(&part[..n]);
            }
        })
    };
    let (status, cancelled) = wait_child(p, &mut child, r, |i| queue.push_back(i))?;
    // A process that the command left in the background can keep the pipes open. So the
    // threads get a short time only, and the answer does not wait for that process.
    let end = Instant::now() + Duration::from_millis(200);
    while !(reader.is_finished() && writer.is_finished()) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    let errors = String::from_utf8_lossy(&said.lock().unwrap()).into_owned();
    eprint!("{errors}");
    let Some(status) = status else {
        if !STOP.load(Ordering::SeqCst) && !cancelled {
            let m = "the command did not end in the time of the request";
            eprintln!("ypeer: {m}");
            p.respond_error(r, "timeout", m)?;
        }
        return Ok(());
    };
    if status.success() {
        return Ok(p.respond(r, None)?);
    }
    let first = errors.lines().next().unwrap_or_default().trim();
    let m = match first.is_empty() {
        true => format!("the command failed: {status}"),
        false => first.to_owned(),
    };
    Ok(p.respond_error(r, "invalid", &m)?)
}

/// Where the data of an owner comes from when the hub asks for it with `load`.
#[derive(Clone, Copy)]
enum Load<'a> {
    /// The output of this command.
    Command(&'a str),
    /// The data that the hub has: the program takes the datastore as its state.
    Hub,
}

/// What each owner does for the hub, and what a command of `ypeer` does not do itself
/// (docs/owner-load-design.md).
struct Duty<'a> {
    datastore: &'a str,
    /// `None`: the owner has no data.
    load: Option<Load<'a>>,
    /// Answer each `check` and each `apply` with `ok`.
    accept: bool,
}

impl Duty<'_> {
    /// Handle `i` if it is a `load`, the result of a `load` or, with `accept`, a change
    /// of another peer. True if it was one of these. The requests that arrive while a
    /// command runs go to `queue`.
    fn done(
        &self,
        p: &mut Peer,
        i: &Incoming,
        queue: &mut VecDeque<Incoming>,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        match i {
            Incoming::Load(r) => {
                println!("load");
                match self.load {
                    Some(Load::Command(command)) => load_once(p, command, r, queue)?,
                    Some(Load::Hub) => {
                        let now = p.get(self.datastore, "/")?;
                        p.respond(r, now.yaml.as_deref())?;
                    }
                    None => p.respond(r, None)?,
                }
            }
            Incoming::Loaded {
                error, warnings, ..
            } => {
                if let Some((code, message)) = error {
                    eprintln!("ypeer: the hub did not take the data: {code}: {message}");
                }
                for w in warnings {
                    eprintln!("ypeer: warning: {w}");
                }
            }
            Incoming::Check(c) | Incoming::Apply(c) if self.accept => {
                p.respond(&c.request, None)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// Run `command` for the load `r`, and answer with its output as the data of the owner.
/// No output is no data. A status that is not 0 answers `denied`. The requests that arrive
/// while the command runs go to `queue`.
fn load_once(
    p: &mut Peer,
    command: &str,
    r: &IncomingCall,
    queue: &mut VecDeque<Incoming>,
) -> Result<(), Box<dyn std::error::Error>> {
    let spawned = Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .process_group(0) // to stop the command with its children
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let m = format!("the command did not start: {e}");
            eprintln!("ypeer: {m}");
            return Ok(p.respond_error(r, "denied", &m)?);
        }
    };
    // a thread reads the output, so a large output does not stop the command
    let mut stdout = child.stdout.take().ok_or("no output of the command")?;
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        b
    });
    let (status, cancelled) = wait_child(p, &mut child, r, |i| queue.push_back(i))?;
    let Some(status) = status else {
        if !STOP.load(Ordering::SeqCst) && !cancelled {
            let m = "the command did not end in the time of the load";
            eprintln!("ypeer: {m}");
            p.respond_error(r, "timeout", m)?;
        }
        return Ok(());
    };
    if !status.success() {
        let m = format!("the command failed: {status}");
        eprintln!("ypeer: {m}");
        return Ok(p.respond_error(r, "denied", &m)?);
    }
    let output = String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned();
    let data = (!output.trim().is_empty()).then_some(output.as_str());
    if let Err(e) = p.respond(r, data) {
        eprintln!("ypeer: {e}");
        return Ok(p.respond_error(r, "invalid", &e.to_string())?);
    }
    Ok(())
}

/// Run `command` for the refresh `r`, put its output at `path`, then answer. While the
/// command runs, the peer serves its connection, so it keeps its lease. The command stops
/// at the time-out of the refresh, at its cancel and at SIGTERM. Refreshes that arrive go to
/// `queue`.
fn provide_once(
    p: &mut Peer,
    datastore: &str,
    path: &str,
    command: &str,
    r: &IncomingCall,
    queue: &mut VecDeque<IncomingCall>,
) -> Result<(), Box<dyn std::error::Error>> {
    let spawned = Command::new("sh")
        .args(["-c", command])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .process_group(0) // to stop the command with its children
        .spawn();
    let mut child = match spawned {
        Ok(c) => c,
        Err(e) => {
            let m = format!("the command did not start: {e}");
            eprintln!("ypeer: {m}");
            return Ok(p.respond_error(r, "denied", &m)?);
        }
    };
    // a thread reads the output, so a large output does not stop the command
    let mut stdout = child.stdout.take().ok_or("no output of the command")?;
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        b
    });
    let (status, cancelled) = wait_child(p, &mut child, r, |i| {
        if let Incoming::Refresh(x) = i {
            queue.push_back(x);
        }
    })?;
    let Some(status) = status else {
        if !STOP.load(Ordering::SeqCst) && !cancelled {
            let m = "the command did not end in the time of the refresh";
            eprintln!("ypeer: {m}");
            p.respond_error(r, "timeout", m)?;
        }
        return Ok(());
    };
    let output = String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned();
    if !status.success() {
        let m = format!("the command failed: {status}");
        eprintln!("ypeer: {m}");
        return Ok(p.respond_error(r, "denied", &m)?);
    }
    // the output is all the data of the path: what it does not name goes
    let written = if output.trim().is_empty() {
        p.remove(datastore, path)
    } else {
        p.edit(datastore, &[Edit::replace(path, &output)], false)
    };
    if let Err(e) = written {
        eprintln!("ypeer: {e}");
        return Ok(p.respond_error(r, "invalid", &e.to_string())?);
    }
    Ok(p.respond(r, None)?)
}

/// The name of a handle, as `register` has it.
fn handle_name(h: &Handle) -> &'static str {
    match h {
        Handle::Call => "call",
        Handle::Refresh => "refresh",
        Handle::Check => "check",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(name: &str) -> DatastoreInfo {
        DatastoreInfo {
            name: name.into(),
            schema: None,
            content: "all".into(),
            config_from: None,
            message_defaults: "keep".into(),
            commit_to: None,
        }
    }

    #[test]
    fn the_first_datastore_of_the_hub_is_the_default() {
        let hub = [info("alpha"), info("beta")];
        assert_eq!(pick_datastore(None, &hub).unwrap(), "alpha");
        assert_eq!(pick_datastore(Some("beta"), &hub).unwrap(), "beta");
    }

    #[test]
    fn an_unknown_datastore_or_a_hub_without_datastores_is_an_error() {
        let hub = [info("alpha"), info("beta")];
        let e = pick_datastore(Some("gamma"), &hub).unwrap_err();
        assert!(e.contains("gamma") && e.contains("alpha, beta"), "{e}");
        assert!(pick_datastore(None, &[]).is_err());
    }
}
