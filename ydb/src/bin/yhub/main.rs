//! `yhub`: the hub of the IPC (docs/ipc-design.md). Peers connect to it
//! with `ypeer` or the `ydb` library; it keeps the merged state,
//! the owner registrations and the requests in flight.

mod settings;

use std::io::Write;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

use settings::Settings;
use ydb::HubServer;

const USAGE: &str = "\
usage: yhub [options]

  -c, --config FILE       read the settings from this file. An option replaces the key
                          of the file with its name
  -l, --listen ADDR       address to serve, repeatable
                          (unix:///path | unix-abstract://name | tcp://host:port;
                          default unix-abstract://yhub)
  -D, --datastore NAME[:KEY=VALUE,...]
                          a datastore of the hub, repeatable (default main).
                          Keys: schema=NAME (default none), validate=syntax|full
                          (default full, syntax for a candidate), persist=DIR,
                          persist_content=all|config (default all),
                          restore=current|stale|after_load,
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
      --refresh-min MS    a get asks the owner of a path for fresh data at most once in
                          this time, also if its owner_reg asks for less (default 100)
      --txn-timeout MS    the owners examine and apply a change in this time, if the
                          request gives no time (default 4000, 1 to 60000)
      --ready-timeout MS  the start is complete after this time, also if an owner of the
                          configuration file did not come (default 30000)
      --restore-wait MS   with restore=after_load, the saved configuration goes in when
                          no owner gave data for this time (default 3000)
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

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = None;
    let mut options: Vec<(&str, String)> = Vec::new();
    let mut verbose = 0u8;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        // the key of the option in the configuration file
        let key = match a.as_str() {
            "-c" | "--config" => "config",
            "-l" | "--listen" => "listen",
            "-D" | "--datastore" => "datastores",
            "--schema" => "schemas",
            "--yang-path" => "yang_path",
            "--id" => "id",
            "--lease-default" => "lease_default",
            "--lease-min" => "lease_min",
            "--lease-max" => "lease_max",
            "--heartbeat" => "heartbeat",
            "--refresh-min" => "refresh_min",
            "--txn-timeout" => "txn_timeout",
            "--ready-timeout" => "ready_timeout",
            "--restore-wait" => "restore_wait",
            "--max-frame" => "max_frame",
            "--io-threads" => "io_threads",
            "--pid-file" => "pid_file",
            "--log-file" => "log_file",
            "--persist-thread" => {
                options.push(("persist_thread", "wait".into()));
                continue;
            }
            "--persist-thread=nowait" => {
                options.push(("persist_thread", "nowait".into()));
                continue;
            }
            "-d" | "--daemon" => {
                options.push(("daemon", "true".into()));
                continue;
            }
            "-v" | "--verbose" => {
                verbose = verbose.saturating_add(1);
                options.push(("verbose", verbose.to_string()));
                continue;
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown option {other}\n{USAGE}").into()),
        };
        let value = args.next().ok_or_else(|| format!("{a} needs a value"))?;
        match key {
            "config" => config = Some(value),
            key => options.push((key, value)),
        }
    }
    let Settings {
        hub,
        listen,
        daemon,
        verbose,
        pid_file,
        log_file,
        ..
    } = Settings::read(config.as_deref(), &options)?;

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

    let mut server = HubServer::new(hub)?;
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
        let mut tmp = p.clone().into_os_string();
        tmp.push(".tmp");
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
