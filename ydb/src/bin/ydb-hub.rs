//! `ydb-hub`: the hub of the IPC (docs/ipc-design.md). Peers connect to it
//! with `ydb peer ...` or the `ydb` library; it keeps the merged state,
//! the claims and the requests in flight.

use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use ydb::{HubOptions, HubServer};

const USAGE: &str = "\
usage: ydb-hub [options]

  -l, --listen ADDR       address to serve, repeatable
                          (unix:///path | unix-abstract://name | tcp://host:port;
                          default unix-abstract://ydb-hub)
  -i, --instance NAME[=KIND]
                          an instance of the hub, repeatable (default main=ydb;
                          only the kind ydb exists so far)
      --id ID             id of the hub (default hub.<pid>)
      --lease-default MS  lease for peers that ask for none (default 10000)
      --lease-min MS      shortest lease (default 1000)
      --lease-max MS      longest lease (default 60000)
      --heartbeat MS      ping a peer that heard nothing for this long (default 3000)
      --max-frame BYTES   largest message (default 16777216)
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
            eprintln!("ydb-hub: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut o = HubOptions::default();
    let mut listen: Vec<String> = Vec::new();
    let mut instances: Vec<(String, String)> = Vec::new();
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
            "-i" | "--instance" => {
                let v = val()?;
                let (n, k) = v.split_once('=').unwrap_or((&v, "ydb"));
                instances.push((n.to_owned(), k.to_owned()));
            }
            "--id" => o.id = val()?,
            "--lease-default" => o.lease_default_ms = num(val()?)?,
            "--lease-min" => o.lease_min_ms = num(val()?)?,
            "--lease-max" => o.lease_max_ms = num(val()?)?,
            "--heartbeat" => o.heartbeat_ms = num(val()?)?,
            "--max-frame" => o.max_frame = num(val()?)? as usize,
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
    if !instances.is_empty() {
        o.instances = instances;
    }
    if listen.is_empty() {
        listen.push("unix-abstract://ydb-hub".into());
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
    log::info!(
        "ydb-hub {} serving {}",
        std::process::id(),
        listen.join(", ")
    );
    let result = server.run(&STOP);
    log::info!("ydb-hub stopping");
    if let Some(p) = &pid_file {
        let _ = std::fs::remove_file(p);
    }
    result?;
    Ok(())
}
