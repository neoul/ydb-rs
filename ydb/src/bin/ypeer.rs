//! `ypeer`: use a hub from the command line.

use std::collections::VecDeque;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ydb::{
    ChangeRequest, DatastoreInfo, DeltaOp, Edit, EditOptions, Handle, Incoming, IncomingGet, Node,
    NodeMetadata, OnLost, Peer, PeerOptions, Registration, Storage,
};

const USAGE: &str = "\
usage: ypeer [options] COMMAND [ARGS]

commands:
  info                       print this peer's id, the hub id and the datastores
  peers [NAME]               list the peers (all, or those called NAME)
  get PATH                   print the content at PATH
  merge PATH YAML            merge YAML at PATH
  delete PATH                delete what is at PATH; an error if nothing is
  remove PATH                like delete, but no error if nothing is there
  event PATH YAML            own PATH and send an event
  watch PATTERN              print changes under PATTERN (* one segment, ** any);
                             `(more)` marks a part of a change that is not the last
  own PATH...                own each PATH until this program stops. A PATH can have
                             `[key=*]` or `*`. The options --get, --refresh,
                             --check, --apply and --reply say what the owner does.
                             Each COMMAND runs with `sh -c`. Without an option, the
                             owner keeps the data of the hub and accepts each change
  storage FILE               save the configuration of the datastore in FILE until this
                             program stops, and put it back after a load of an owner
                             and after a start of the hub. The default name is `store`
  lock                       lock the datastore until this program stops
  commit, discard, validate  work with a datastore, for example -D candidate commit
  call PATH [YAML]           ask the owner of PATH to do something, print the answer

options:
  -a, --addr ADDR            hub address (default: $YDB_HUB or unix-abstract://yhub)
  -D, --datastore NAME       datastore of the hub (default: the first datastore of the hub)
  -n, --name NAME            name of this peer (default ypeer, and store for `store`)
  -p, --priority N           priority of the owner (default 0)
      --owner                merge, delete, remove: own PATH first. Only its owner
                             writes a state node
      --group NAME           the group of the owner. One path has the owners of one
                             group only
      --on-lost remove|stale|keep
                             what happens to the data when this peer is lost
                             (merge: default keep; own: default stale)
      --no-initial           watch: do not print the current content first
      --content all|config|state
                             get: the kind of the nodes (default all). config and
                             state need a datastore with a schema
      --metadata             get: print a second YAML document after the content: the
                             time when each node changed, and the owners
  -c, --count N              watch: stop after N messages. own: stop after N requests
                             (the first --get after the start does not count)
  -T, --timeout MS           call, get: time out (default 5000). get: the longest
                             time that the hub waits for fresh data. merge, delete,
                             remove, commit: the time that the owners have to apply
                             the change (default: the time of the hub)
      --get COMMAND          own: the data of the owner. COMMAND runs after the start,
                             and with --refresh when a peer reads a PATH. Its output
                             is YAML: one tree from the root. No output is no data.
                             YDB_PATHS has the paths that the hub wants, one for each
                             line. YDB_INITIAL is 1 for the first run, then 0. Until
                             the first run ends with status 0, no other peer changes
                             the PATHs
      --refresh MS           own: run the COMMAND of --get when a peer reads, at most
                             once in this time
      --check COMMAND        own: say if a change of another peer is good, and change
                             nothing. The input and the status are those of --apply
      --apply COMMAND        own: apply a change of another peer before it gets into
                             the datastore. The input of COMMAND is YAML: the list of
                             differences, each with `op` (created, modified,
                             deleted), `path`, `old` and `new`. An entry is a leaf, a
                             value of a leaf-list, an entry of a list or a container
                             with presence. Status 0 accepts the change. Another
                             status refuses it with the first line of stderr. To take
                             a change back, COMMAND runs again with the list the
                             other way
      --reply YAML           own: answer each call with YAML
      --max-frame BYTES      largest message (default 16777216, at most 33554432)
  -h, --help";

/// Print the warnings of the last edit: what the hub found and did not refuse
/// (docs/owner-edit-design.md). With the warning `in_use`, the hub did not take the data
/// and asks the owner for it later. This command does not stay for that request, so the
/// result is an error.
fn print_warnings(p: &Peer) -> std::result::Result<(), String> {
    for w in p.warnings() {
        eprintln!("ypeer: warning: {w}");
    }
    match p.warnings().iter().any(|w| w.code == "in_use") {
        true => Err("the hub did not take the data. Send it again".into()),
        false => Ok(()),
    }
}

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
    name: Option<String>,
    priority: i64,
    owner: bool,
    group: Option<String>,
    on_lost: Option<String>,
    initial: bool,
    content: ydb::Nodes,
    metadata: bool,
    count: Option<usize>,
    timeout: Option<u64>,
    get: Option<String>,
    refresh: Option<u64>,
    check: Option<String>,
    apply: Option<String>,
    reply: Option<String>,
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

/// The metadata of a read as YAML, with each time as text.
fn metadata_text(m: &NodeMetadata) -> String {
    let entry = |members: Vec<(&str, String)>| {
        let mut e = Node::omap();
        for (name, text) in members {
            e.insert(name, Node::scalar(text));
        }
        e
    };
    let list = |entries: Vec<Node>| {
        let mut l = Node::seq();
        entries.into_iter().for_each(|e| l.push(e));
        l
    };
    let time = |t: &ydb::Modified| {
        let mut e = vec![("path", t.path.clone())];
        e.extend(t.time_ms.map(|ms| ("time", time_text(ms))));
        entry(e)
    };
    let owner = |o: &ydb::NodeOwner| {
        let mut e = vec![("path", o.path.clone()), ("name", o.name.clone())];
        e.extend(o.group.clone().map(|g| ("group", g)));
        e.extend(o.lost.then(|| ("lost", "true".to_owned())));
        entry(e)
    };
    let mut all = Node::map();
    all.insert("modified", list(m.modified.iter().map(time).collect()));
    all.insert("owners", list(m.owners.iter().map(owner).collect()));
    all.to_yaml()
}

/// Milliseconds since 1970-01-01 UTC as `YYYY-MM-DDThh:mm:ss.mmmZ` (RFC 3339).
fn time_text(ms: u64) -> String {
    let (mut days, rest) = (ms / 86_400_000, ms % 86_400_000);
    let leap = |y: u64| (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
    let mut year = 1970;
    while days >= 365 + u64::from(leap(year)) {
        days -= 365 + u64::from(leap(year));
        year += 1;
    }
    let february = 28 + u64::from(leap(year));
    let mut month = 1;
    for length in [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31] {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    let (day, s) = (days + 1, rest / 1000);
    let (hour, minute, second, ms) = (s / 3600, s / 60 % 60, s % 60, rest % 1000);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{ms:03}Z")
}

fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
    let mut o = Opts {
        addr: std::env::var("YDB_HUB").unwrap_or_else(|_| "unix-abstract://yhub".into()),
        datastore: None,
        name: None,
        priority: 0,
        owner: false,
        group: None,
        on_lost: None,
        initial: true,
        content: ydb::Nodes::All,
        metadata: false,
        count: None,
        timeout: None,
        get: None,
        refresh: None,
        check: None,
        apply: None,
        reply: None,
        max_frame: None,
    };
    let mut rest = Vec::new();
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut val = || it.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "-a" | "--addr" => o.addr = val()?,
            "-D" | "--datastore" => o.datastore = Some(val()?),
            "-n" | "--name" => o.name = Some(val()?),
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
            "--metadata" => o.metadata = true,
            "-c" | "--count" => {
                o.count = Some(val()?.parse().map_err(|_| "count must be a number")?)
            }
            "--max-frame" => {
                o.max_frame = Some(val()?.parse().map_err(|_| "max-frame must be a number")?)
            }
            "-T" | "--timeout" => {
                o.timeout = Some(val()?.parse().map_err(|_| "timeout must be a number")?)
            }
            "--get" => o.get = Some(val()?),
            "--check" => o.check = Some(val()?),
            "--apply" => o.apply = Some(val()?),
            "--reply" => o.reply = Some(val()?),
            "--refresh" => {
                o.refresh = Some(val()?.parse().map_err(|_| "refresh must be a number")?)
            }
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
    let name = match cmd.as_str() {
        "storage" => "store",
        _ => "ypeer",
    };
    let mut options = PeerOptions::new(o.name.as_deref().unwrap_or(name));
    if let Some(n) = o.max_frame {
        options.max_frame = n;
    }
    let mut p = Peer::connect(&o.addr, options.clone())?;
    let inst = if matches!(cmd.as_str(), "info" | "peers") {
        String::new()
    } else {
        pick_datastore(o.datastore.as_deref(), p.datastores())?
    };
    if cmd == "storage" {
        let file = arg(0, "FILE")?;
        drop(p);
        let mut storage = Storage::open(&o.addr, options, &inst, file)?;
        while !STOP.load(Ordering::SeqCst) {
            for line in storage.serve(Duration::from_millis(200))? {
                eprintln!("ypeer: {line}");
            }
        }
        // what the hub sent before the signal goes into the file
        storage.serve(Duration::ZERO)?;
        return Ok(());
    }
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
        "peers" => {
            for s in p.list_peers(args.first().map(String::as_str))? {
                let info: Vec<String> = s.info.iter().map(|(k, v)| format!("{k}={v}")).collect();
                println!("{}\t{}\t{}\t{}", s.id, s.name, s.transport, info.join(" "));
                // one line for each registration: number, datastore, roles, handles,
                // priority, paths, and `refresh_ms` if the owner has it
                for r in &s.registrations {
                    let mut roles = Vec::new();
                    roles.extend(r.subscriber.then_some("subscriber"));
                    roles.extend(r.owner.then_some("owner"));
                    let handles: Vec<&str> = r.handles.iter().map(handle_name).collect();
                    let refresh = r.refresh.map(|t| format!("\trefresh_ms={}", t.as_millis()));
                    println!(
                        "\t{}\t{}\t{}\t{}\t{}\t{}{}",
                        r.reg,
                        r.datastore,
                        roles.join(","),
                        handles.join(","),
                        r.priority,
                        r.paths.join(" "),
                        refresh.unwrap_or_default()
                    );
                }
            }
        }
        "get" => {
            let path = arg(0, "PATH")?;
            let c = match o.metadata {
                true => p.get_metadata(&inst, path, o.content, Some(wait))?,
                false => p.get_nodes(&inst, path, o.content, Some(wait))?,
            };
            for path in &c.stale {
                eprintln!("ypeer: stale: {path}");
            }
            for path in &c.unrefreshed {
                eprintln!("ypeer: unrefreshed: {path}");
            }
            if let Some(y) = &c.yaml {
                print!("{y}");
            }
            if let Some(m) = &c.metadata {
                print!("---\n{}", metadata_text(m));
            }
            if c.yaml.is_none() {
                return Err("nothing there".into());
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
            let taken = print_warnings(&p);
            // An owner that goes without `unregister` is lost, and its path stays closed
            // for the other peers (docs/owner-load-design.md).
            if let Some(reg) = reg {
                p.unregister(reg)?;
            }
            taken?;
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
            let taken = print_warnings(&p);
            if let Some(reg) = reg {
                p.unregister(reg)?;
            }
            taken?;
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
        "own" => {
            let path = arg(0, "PATH")?;
            if let Some(text) = args.iter().find(|a| !a.starts_with('/')) {
                let m = format!("`{text}` is not a PATH. What the owner does is an option");
                return Err(m.into());
            }
            if o.refresh.is_some() && o.get.is_none() {
                return Err("--refresh needs --get".into());
            }
            let mut handles = Vec::new();
            handles.extend(o.reply.is_some().then_some(Handle::Call));
            handles.extend(o.check.is_some().then_some(Handle::Check));
            p.register(
                &inst,
                path,
                Registration {
                    handles,
                    more_paths: args[1..].to_vec(),
                    refresh: o.refresh.map(Duration::from_millis),
                    on_lost: o.on_lost.as_deref().unwrap_or("stale").parse()?,
                    ..owner(o.priority)
                },
            )?;
            let mut n = 0usize;
            // the requests that arrived while a command ran
            let mut queue = VecDeque::new();
            while !STOP.load(Ordering::SeqCst) && o.count.is_none_or(|c| n < c) {
                if queue.is_empty() {
                    queue.extend(p.poll(Duration::from_millis(200))?);
                }
                if let Some(i) = queue.pop_front() {
                    n += usize::from(own_once(&mut p, &o, &inst, i, &mut queue)?);
                }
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
fn changes_yaml(change: &ChangeRequest) -> String {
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

/// The request that a command runs for.
struct Asked<'a> {
    from: &'a str,
    id: u64,
    timeout_ms: u64,
}

/// Wait for `child`, which runs for the request `r`. While it runs, the peer serves its
/// connection, so it keeps its lease, and `queue` gets each event that is not the cancel
/// of `r`. The command stops at the time-out of the request, at its cancel and at SIGTERM.
/// The result is the status of the command, and `None` if it was stopped. The second value
/// says if the hub cancelled the request.
fn wait_child(
    p: &mut Peer,
    child: &mut std::process::Child,
    r: &Asked<'_>,
    queue: &mut VecDeque<Incoming>,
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
                i => queue.push_back(i),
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
    change: &ChangeRequest,
    queue: &mut VecDeque<Incoming>,
) -> Result<(), Box<dyn std::error::Error>> {
    let r = &change.request;
    let asked = Asked {
        from: &r.from,
        id: r.id,
        timeout_ms: r.timeout_ms,
    };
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
    let (status, cancelled) = wait_child(p, &mut child, &asked, queue)?;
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

/// Handle one event of the owner of `ypeer own`. The events that arrive while a command
/// runs go to `queue`. True if the event was a request that counts for `--count`: each one
/// but the first `get`.
fn own_once(
    p: &mut Peer,
    o: &Opts,
    datastore: &str,
    event: Incoming,
    queue: &mut VecDeque<Incoming>,
) -> Result<bool, Box<dyn std::error::Error>> {
    match event {
        Incoming::Get(g) => {
            let first = if g.initial { " (initial)" } else { "" };
            println!("get {}{first}", g.paths.join(" "));
            match &o.get {
                Some(command) => get_once(p, command, &g, queue)?,
                // the program takes the data of the hub as its own
                None => {
                    let now = p.get(datastore, "/")?;
                    p.respond_get(&g, now.yaml.as_deref())?;
                }
            }
            return Ok(!g.initial);
        }
        Incoming::Check(c) => {
            println!("check");
            change_once(p, o.check.as_deref(), &c, queue)?;
        }
        Incoming::Apply(c) => {
            println!("apply");
            change_once(p, o.apply.as_deref(), &c, queue)?;
        }
        Incoming::Call(r) => {
            println!("call {} {} from {}", r.id, r.path, r.from);
            p.respond(&r, o.reply.as_deref())?;
        }
        Incoming::LoadResult {
            error, warnings, ..
        } => {
            if let Some(e) = error {
                eprintln!("ypeer: the hub did not take the data: {e}");
            }
            for w in warnings {
                eprintln!("ypeer: warning: {w}");
            }
            return Ok(false);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Run `command` for `change`, or accept the change without a command.
fn change_once(
    p: &mut Peer,
    command: Option<&str>,
    change: &ChangeRequest,
    queue: &mut VecDeque<Incoming>,
) -> Result<(), Box<dyn std::error::Error>> {
    match command {
        Some(command) => apply_once(p, command, change, queue),
        None => Ok(p.respond(&change.request, None)?),
    }
}

/// Run `command` for the `get` of the hub, and answer with its output as the data of the
/// owner. No output is no data. A status that is not 0 answers `denied`.
fn get_once(
    p: &mut Peer,
    command: &str,
    g: &IncomingGet,
    queue: &mut VecDeque<Incoming>,
) -> Result<(), Box<dyn std::error::Error>> {
    let spawned = Command::new("sh")
        .args(["-c", command])
        .env("YDB_PATHS", g.paths.join("\n"))
        .env("YDB_INITIAL", if g.initial { "1" } else { "0" })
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
            return Ok(p.respond_get_error(g, "denied", &m)?);
        }
    };
    // a thread reads the output, so a large output does not stop the command
    let mut stdout = child.stdout.take().ok_or("no output of the command")?;
    let reader = std::thread::spawn(move || {
        let mut b = Vec::new();
        let _ = stdout.read_to_end(&mut b);
        b
    });
    let asked = Asked {
        from: &g.from,
        id: g.id,
        timeout_ms: g.timeout_ms,
    };
    let (status, cancelled) = wait_child(p, &mut child, &asked, queue)?;
    let Some(status) = status else {
        if !STOP.load(Ordering::SeqCst) && !cancelled {
            let m = "the command did not end in the time of the request";
            eprintln!("ypeer: {m}");
            p.respond_get_error(g, "timeout", m)?;
        }
        return Ok(());
    };
    if !status.success() {
        let m = format!("the command failed: {status}");
        eprintln!("ypeer: {m}");
        return Ok(p.respond_get_error(g, "denied", &m)?);
    }
    let output = String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned();
    let data = (!output.trim().is_empty()).then_some(output.as_str());
    if let Err(e) = p.respond_get(g, data) {
        eprintln!("ypeer: {e}");
        return Ok(p.respond_get_error(g, "invalid", &e.to_string())?);
    }
    Ok(())
}

/// The name of a handle, as `register` has it.
fn handle_name(h: &Handle) -> &'static str {
    match h {
        Handle::Call => "call",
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

    #[test]
    fn a_time_is_the_date_and_the_time_in_utc() {
        let cases = [
            (0, "1970-01-01T00:00:00.000Z"),
            (951_782_399_999, "2000-02-28T23:59:59.999Z"),
            (951_782_400_000, "2000-02-29T00:00:00.000Z"),
            (1_798_156_800_000, "2026-12-25T00:00:00.000Z"),
            (1_798_761_599_001, "2026-12-31T23:59:59.001Z"),
            (4_107_542_400_000, "2100-03-01T00:00:00.000Z"),
        ];
        for (ms, text) in cases {
            assert_eq!(time_text(ms), text);
        }
    }
}
