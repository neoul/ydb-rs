//! `yhub`: the hub of the IPC (docs/ipc-design.md). Peers connect to it
//! with `ypeer` or the `ydb` library; it keeps the merged state,
//! the owner registrations and the requests in flight.

use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use ydb::{DatastoreSpec, HubOptions, HubServer, PersistThread, SchemaSpec};

const USAGE: &str = "\
usage: yhub [options]

  -l, --listen ADDR       address to serve, repeatable
                          (unix:///path | unix-abstract://name | tcp://host:port;
                          default unix-abstract://yhub)
  -D, --datastore NAME[:KEY=VALUE,...]
                          a datastore of the hub, repeatable (default main).
                          Keys: write_permission=owner|any (default owner),
                          schema=NAME (default none), validate=syntax|full
                          (default syntax for owner, full for any), persist=DIR,
                          persist_content=all|config (default all), restore=current|stale,
                          content=all|config (default all), config_from=NAME,
                          message_defaults=keep|add (default keep), commit_to=NAME.
      --schema NAME=FILE[,FILE]
                          a schema of YANG modules, repeatable
      --yang-path DIR     where to find imported modules, repeatable
      --id ID             id of the hub (default hub.<pid>)
      --lease-default MS  lease for peers that ask for none (default 10000)
      --lease-min MS      shortest lease (default 1000)
      --lease-max MS      longest lease (default 60000)
      --heartbeat MS      ping a peer that heard nothing for this long (default 3000)
      --preempt-grace MS  after the start, follow the priority of each owner_reg for this
                          long: a owner_reg with preempt false does not wait (default 10000)
      --refresh-min MS    a get asks the owner of a path for fresh data at most once in
                          this time, also if its owner_reg asks for less (default 100)
      --txn-timeout MS    the owners examine and apply a change in this time, if the
                          request gives no time (default 4000, 1 to 60000)
      --max-frame BYTES   largest message (default 16777216, at most 33554432)
      --io-threads N      threads for the sockets and the YAML of the messages (default 0:
                          the thread of the hub does this; at most 64)
      --persist-thread[=nowait]
                          another thread writes the files of the saved datastores.
                          With `nowait`, the hub answers an edit before it is on the disk
  -d, --daemon            run in the background
      --pid-file FILE     write the process id here (removed at exit)
      --log-file FILE     write the log here (default: stderr; with --daemon, none)
  -v, --verbose           log more (repeat for debug)
  -h, --help";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

struct Logger {
    file: Option<std::sync::Mutex<std::fs::File>>,
    level: log::LevelFilter,
}

impl log::Log for Logger {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= self.level
    }

    fn log(&self, r: &log::Record) {
        if !self.enabled(r.metadata()) {
            return;
        }
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let line = format!("{secs} {} {}\n", r.level(), r.args());
        match &self.file {
            Some(f) => {
                let _ = f.lock().map(|mut f| f.write_all(line.as_bytes()));
            }
            None => {
                let _ = std::io::stderr().write_all(line.as_bytes());
            }
        }
    }

    fn flush(&self) {}
}

fn absolute(p: &str) -> Result<String, Box<dyn std::error::Error>> {
    let path = std::path::Path::new(p);
    Ok(if path.is_absolute() {
        p.to_owned()
    } else {
        std::env::current_dir()?
            .join(path)
            .to_string_lossy()
            .into_owned()
    })
}

/// Detach from the terminal: the parent returns to the shell at once, the child
/// continues. The sockets are already bound, so address errors were reported
/// before.
fn daemonize() -> Result<(), Box<dyn std::error::Error>> {
    // SAFETY: the process is single threaded here; the parent leaves with
    // `_exit` so that destructors (which would remove the socket files) do not run.
    unsafe {
        match libc::fork() {
            -1 => return Err(std::io::Error::last_os_error().into()),
            0 => {}
            _ => libc::_exit(0),
        }
        if libc::setsid() == -1 {
            return Err(std::io::Error::last_os_error().into());
        }
        // No second fork: the daemon never opens a terminal by itself.
        libc::chdir(c"/".as_ptr());
        let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
        if null >= 0 {
            libc::dup2(null, 0);
            libc::dup2(null, 1);
            libc::dup2(null, 2);
            if null > 2 {
                libc::close(null);
            }
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("yhub: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Read `NAME[:KEY=VALUE,...]` into a datastore setting.
fn parse_datastore(text: &str) -> Result<DatastoreSpec, String> {
    let (name, rest) = text.split_once(':').unwrap_or((text, ""));
    if name.is_empty() {
        return Err(format!("datastore `{text}` has no name"));
    }
    let mut d = DatastoreSpec::owner(name);
    for item in rest.split(',').filter(|i| !i.is_empty()) {
        match item.split_once('=') {
            Some(("write_permission", v)) => d.write_permission = v.to_owned(),
            Some(("schema", v)) => d.schema = Some(v.to_owned()),
            Some(("validate", v)) => d.validate = Some(v.to_owned()),
            Some(("content", v)) => d.content = Some(v.to_owned()),
            Some(("config_from", v)) => d.config_from = Some(v.to_owned()),
            Some(("message_defaults", v)) => d.message_defaults = Some(v.to_owned()),
            Some(("commit_to", v)) => d.commit_to = Some(v.to_owned()),
            Some(("persist", v)) => d.persist = Some(v.into()),
            Some(("persist_content", v)) => d.persist_content = Some(v.to_owned()),
            Some(("restore", v)) => d.restore = Some(v.to_owned()),
            _ => return Err(format!("datastore `{name}`: bad setting `{item}`")),
        }
    }
    Ok(d)
}

/// Read `NAME=FILE[,FILE]` into a schema setting.
fn parse_schema(text: &str) -> Result<SchemaSpec, String> {
    let (name, files) = text.split_once('=').unwrap_or((text, ""));
    let files: Vec<_> = files
        .split(',')
        .filter(|f| !f.is_empty())
        .map(Into::into)
        .collect();
    if name.is_empty() || files.is_empty() {
        return Err(format!("schema `{text}` is not NAME=FILE[,FILE]"));
    }
    Ok(SchemaSpec {
        name: name.to_owned(),
        files,
        search: Vec::new(),
    })
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut search: Vec<std::path::PathBuf> = Vec::new();
    let mut o = HubOptions::default();
    let mut listen: Vec<String> = Vec::new();
    let mut datastores: Vec<DatastoreSpec> = Vec::new();
    let (mut daemon, mut verbose) = (false, 0u8);
    let (mut pid_file, mut log_file) = (None::<String>, None::<String>);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or_else(|| format!("{a} needs a value"));
        let num = |s: String| {
            s.parse::<u64>()
                .map_err(|_| format!("{a}: `{s}` is not a number"))
        };
        match a.as_str() {
            "-l" | "--listen" => listen.push(val()?),
            "-D" | "--datastore" => datastores.push(parse_datastore(&val()?)?),
            "--schema" => o.schemas.push(parse_schema(&val()?)?),
            "--yang-path" => search.push(val()?.into()),
            "--id" => o.id = val()?,
            "--lease-default" => o.lease_default_ms = num(val()?)?,
            "--lease-min" => o.lease_min_ms = num(val()?)?,
            "--lease-max" => o.lease_max_ms = num(val()?)?,
            "--heartbeat" => o.heartbeat_ms = num(val()?)?,
            "--preempt-grace" => o.preempt_grace_ms = num(val()?)?,
            "--refresh-min" => o.refresh_min_ms = num(val()?)?,
            "--txn-timeout" => o.txn_timeout_ms = num(val()?)?,
            "--max-frame" => o.max_frame = num(val()?)? as usize,
            "--io-threads" => o.io_threads = num(val()?)? as usize,
            "--persist-thread" => o.persist_thread = PersistThread::Wait,
            "--persist-thread=nowait" => o.persist_thread = PersistThread::NoWait,
            "-d" | "--daemon" => daemon = true,
            "--pid-file" => pid_file = Some(absolute(&val()?)?),
            "--log-file" => log_file = Some(absolute(&val()?)?),
            "-v" | "--verbose" => verbose = verbose.saturating_add(1),
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown option {other}\n{USAGE}").into()),
        }
    }
    if !datastores.is_empty() {
        o.datastores = datastores;
    }
    for s in &mut o.schemas {
        s.search = search.clone();
    }
    if listen.is_empty() {
        listen.push("unix-abstract://yhub".into());
    }

    let file = match &log_file {
        Some(f) => Some(std::sync::Mutex::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(f)?,
        )),
        None => None,
    };
    let level = match verbose {
        0 => log::LevelFilter::Info,
        1 => log::LevelFilter::Debug,
        _ => log::LevelFilter::Trace,
    };
    // A daemon without a log file has nowhere to write: it logs nothing.
    let level = if daemon && file.is_none() {
        log::LevelFilter::Off
    } else {
        level
    };
    let logger: &'static Logger = Box::leak(Box::new(Logger { file, level }));
    let _ = log::set_logger(logger);
    log::set_max_level(level);

    let mut server = HubServer::new(o)?;
    for a in &listen {
        server.listen(a)?;
    }

    if daemon {
        daemonize()?;
    }
    // SAFETY: the handler only stores into an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    if let Some(p) = &pid_file {
        // Written whole, then renamed, so that a reader never sees a part.
        let tmp = format!("{p}.tmp");
        std::fs::write(&tmp, format!("{}\n", std::process::id()))?;
        std::fs::rename(&tmp, p)?;
    }
    log::info!("yhub {} serving {}", std::process::id(), listen.join(", "));
    let result = server.run(&STOP);
    log::info!("yhub stopping");
    if let Some(p) = &pid_file {
        let _ = std::fs::remove_file(p);
    }
    result?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{parse_datastore, parse_schema};

    #[test]
    fn a_datastore_option_has_a_name_and_optional_settings() {
        let d = parse_datastore("main").unwrap();
        assert_eq!(
            (d.name.as_str(), d.write_permission.as_str(), d.schema),
            ("main", "owner", None)
        );
        let d = parse_datastore("running:write_permission=any,schema=device").unwrap();
        assert_eq!(d.name, "running");
        assert_eq!(d.write_permission, "any");
        assert_eq!(d.schema.as_deref(), Some("device"));
        let d = parse_datastore("operational:content=all,config_from=running,message_defaults=add")
            .unwrap();
        assert_eq!(d.message_defaults.as_deref(), Some("add"));
        assert_eq!(d.content.as_deref(), Some("all"));
        assert_eq!(d.config_from.as_deref(), Some("running"));
        let d = parse_datastore("candidate:commit_to=running").unwrap();
        assert_eq!(d.commit_to.as_deref(), Some("running"));
    }

    #[test]
    fn a_bad_datastore_option_is_refused() {
        assert!(parse_datastore("").is_err());
        assert!(parse_datastore(":schema=x").is_err());
        assert!(parse_datastore("a:colour=red").is_err());
        assert!(parse_datastore("a:config_from").is_err());
        assert!(parse_datastore("a:schema").is_err());
    }

    #[test]
    fn a_schema_option_is_a_name_and_files() {
        let d = parse_datastore("a:schema=s,validate=full").unwrap();
        assert_eq!(d.validate.as_deref(), Some("full"));
        let s = parse_schema("device=a.yang,b.yang").unwrap();
        assert_eq!((s.name.as_str(), s.files.len()), ("device", 2));
        for bad in ["device", "=a.yang", "device="] {
            assert!(parse_schema(bad).is_err(), "{bad}");
        }
    }
}
