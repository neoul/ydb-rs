//! `yyang`: check YANG modules and show them as a tree (docs/yyang-design.md).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;

use ydb::{SchemaSet, Warning, WarningClass};

const USAGE: &str = "\
usage: yyang check PATH... [-p DIR]... [-v]
       yyang tree FILE... [-p DIR]... [--features MODULE:F1,F2]...

commands:
  check PATH...   load each module alone and report what it gives; a PATH that is a
                  directory gives its .yang files
  tree FILE...    load the modules together and print them as a tree

options:
  -p, --path DIR             where to find imported modules, repeatable; each directory
                             in PATH and the directory of each file are searched too
  -v, --verbose              check: print each warning with its module and line
      --features MOD:F1,F2   tree: switch on only these features of MOD, repeatable;
                             `MOD:` switches off all its features
  -h, --help

exit: 0 each module loads and no warning is of class Unresolved or Conformance,
      1 a module does not load or a warning is of such a class, 2 a wrong command line";

/// A wrong command line.
struct Usage(String);

struct Opts {
    command: String,
    paths: Vec<PathBuf>,
    search: Vec<PathBuf>,
    verbose: bool,
    features: Vec<(String, Vec<String>)>,
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let o = match parse(args) {
        Ok(o) => o,
        Err(Usage(m)) => {
            eprintln!("yyang: {m}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let ok = match o.command.as_str() {
        "check" => check(&o),
        _ => tree(&o),
    };
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

fn parse(args: Vec<String>) -> Result<Opts, Usage> {
    let mut it = args.into_iter();
    let command = it
        .next()
        .ok_or_else(|| Usage("a command is expected".into()))?;
    if command != "check" && command != "tree" {
        return Err(Usage(format!("unknown command `{command}`")));
    }
    let mut o = Opts {
        command,
        paths: Vec::new(),
        search: Vec::new(),
        verbose: false,
        features: Vec::new(),
    };
    while let Some(a) = it.next() {
        let mut value = || {
            it.next()
                .ok_or_else(|| Usage(format!("`{a}` needs a value")))
        };
        match a.as_str() {
            "-p" | "--path" => o.search.push(value()?.into()),
            "-v" | "--verbose" if o.command == "check" => o.verbose = true,
            "--features" if o.command == "tree" => {
                let v = value()?;
                let Some((m, list)) = v.split_once(':') else {
                    return Err(Usage(format!("`--features {v}`: MODULE:F1,F2 is expected")));
                };
                let names = list
                    .split(',')
                    .filter(|f| !f.is_empty())
                    .map(str::to_owned)
                    .collect();
                o.features.push((m.to_owned(), names));
            }
            _ if a.starts_with('-') => return Err(Usage(format!("unknown option `{a}`"))),
            _ => o.paths.push(a.into()),
        }
    }
    if o.paths.is_empty() {
        return Err(Usage(format!("`{}` needs a path", o.command)));
    }
    Ok(o)
}

/// A new lenient schema that searches `o.search` and the directories of `paths`.
fn schema(o: &Opts, paths: &[PathBuf]) -> SchemaSet {
    let mut s = SchemaSet::new();
    s.set_lenient_schema(true);
    for d in &o.search {
        s.add_search_path(d);
    }
    for p in paths {
        let d = if p.is_dir() {
            Some(p.as_path())
        } else {
            p.parent()
        };
        if let Some(d) = d.filter(|d| !d.as_os_str().is_empty()) {
            s.add_search_path(d);
        }
    }
    s
}

/// Does a strict load refuse a module with warning `w`?
fn blocks(w: &Warning) -> bool {
    matches!(
        w.kind.class(),
        WarningClass::Unresolved | WarningClass::Conformance
    )
}

/// The files to check: each file in `paths`, and the `.yang` files of each directory.
fn files(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in paths {
        let Ok(dir) = std::fs::read_dir(p) else {
            out.push(p.clone());
            continue;
        };
        let mut found: Vec<PathBuf> = dir
            .flatten()
            .map(|e| e.path())
            .filter(|f| f.is_file() && f.extension().is_some_and(|e| e == "yang"))
            .collect();
        found.sort();
        out.extend(found);
    }
    out
}

fn check(o: &Opts) -> bool {
    let (mut ok, mut warned, mut failed, mut blocked) = (0, 0, 0, false);
    let mut kinds = BTreeMap::<String, usize>::new();
    let list = files(&o.paths);
    for f in &list {
        let mut s = schema(o, &o.paths);
        if let Some(d) = f.parent() {
            s.add_search_path(d);
        }
        match s.load_file(f) {
            Err(e) => {
                failed += 1;
                println!("FAIL {}: {e}", f.display());
            }
            Ok(_) if s.warnings().is_empty() => {
                ok += 1;
                println!("ok {}", f.display());
            }
            Ok(_) => {
                warned += 1;
                println!("warn {}: {} warning(s)", f.display(), s.warnings().len());
                for w in s.warnings() {
                    blocked |= blocks(w);
                    *kinds
                        .entry(format!("{:?} ({:?})", w.kind, w.kind.class()))
                        .or_default() += 1;
                    if o.verbose {
                        println!("  {w}");
                    }
                }
            }
        }
    }
    println!(
        "{} files: {ok} ok, {warned} with warnings, {failed} failed",
        list.len()
    );
    for (k, n) in &kinds {
        println!("  {n:5}  {k}");
    }
    failed == 0 && !blocked
}

fn tree(o: &Opts) -> bool {
    let mut s = schema(o, &o.paths);
    for f in &o.paths {
        if let Err(e) = s.load_file(f) {
            eprintln!("yyang: {}: {e}", f.display());
            return false;
        }
    }
    for (m, names) in &o.features {
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        if let Err(e) = s.set_features(m, &names) {
            eprintln!("yyang: --features {m}: {e}");
            return false;
        }
    }
    print!("{}", s.tree());
    for w in s.warnings() {
        eprintln!("yyang: warning: {w}");
    }
    !s.warnings().iter().any(blocks)
}
