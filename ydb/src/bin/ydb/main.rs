//! `ydb` command-line tool: load, edit and query YAML DataBlocks.

use std::io::Read;
use std::process::ExitCode;

use ydb::Ydb;

const USAGE: &str = "\
usage: ydb [options]

data:
  -f, --file FILE         merge a YAML file (repeatable)
  -i, --input             merge YAML read from stdin
      --write  PATH=VALUE set a value (slash path or yq: '.a.b = 1')
      --remove PATH       remove the nodes at PATH, no error if none is there
      --read   PATH       print the value at PATH
  -q, --query  EXPR       print every match of a yq-style expression
  -d, --dump              print the whole tree as YAML at the end
  -j, --json   PATH       print the subtree at PATH as JSON

yang:
  -y, --yang FILE         load a YANG module (repeatable); writes are checked
  -Y, --yang-path DIR     directory to search for imported modules (repeatable)
  -t, --tree              print the loaded modules as a tree
  -V, --validate          check the whole tree; exit 1 if there are issues
      --lenient           keep data the modules do not define (default: reject)
      --lenient-schema    load modules that have unresolved references (default: fail)

other:
  -v, --verbose           print every change (c/r/d) as it happens
  -n, --name NAME         name of the data block (default ydb)

The hub `yhub` and the peer `ypeer` are separate commands.
  -h, --help";

enum Action {
    File(String),
    Stdin,
    Write(String),
    Remove(String),
    Read(String),
    Query(String),
    Json(String),
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ydb: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let mut actions = Vec::new();
    let (mut dump, mut verbose, mut name) = (false, false, "ydb".to_owned());
    let (mut yang, mut yang_path, mut tree, mut validate, mut lenient, mut lenient_schema) =
        (Vec::new(), Vec::new(), false, false, false, false);
    while let Some(a) = args.next() {
        let mut val = || args.next().ok_or_else(|| format!("{a} needs a value"));
        match a.as_str() {
            "-f" | "--file" => actions.push(Action::File(val()?)),
            "-i" | "--input" => actions.push(Action::Stdin),
            "--write" => actions.push(Action::Write(val()?)),
            "--remove" => actions.push(Action::Remove(val()?)),
            "--read" => actions.push(Action::Read(val()?)),
            "-q" | "--query" => actions.push(Action::Query(val()?)),
            "-j" | "--json" => actions.push(Action::Json(val()?)),
            "-d" | "--dump" => dump = true,
            "-v" | "--verbose" => verbose = true,
            "-n" | "--name" => name = val()?,
            "-y" | "--yang" => yang.push(val()?),
            "-Y" | "--yang-path" => yang_path.push(val()?),
            "-t" | "--tree" => tree = true,
            "-V" | "--validate" => validate = true,
            "--lenient" => lenient = true,
            "--lenient-schema" => lenient_schema = true,
            "-h" | "--help" => {
                println!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown option {other}\n{USAGE}").into()),
        }
    }

    let mut db = Ydb::new(name);
    for d in &yang_path {
        db.add_yang_path(d);
    }
    // `set_lenient_schema` makes a schema. Without modules, an empty schema would
    // refuse all data.
    if lenient_schema && !yang.is_empty() {
        db.set_lenient_schema(true);
    }
    for f in &yang {
        db.load_yang(f)?;
    }
    db.set_strict(!lenient);
    if let Some(s) = db.schema() {
        for w in s.warnings() {
            eprintln!("ydb: warning: {w}");
        }
        if tree {
            print!("{}", s.tree());
        }
    }
    if verbose {
        db.on_write("/", |_, c| println!("{c}"))?;
    }
    for act in actions {
        match act {
            Action::File(f) => db.load(&f)?,
            Action::Stdin => {
                let mut s = String::new();
                std::io::stdin().read_to_string(&mut s)?;
                db.write(&s)?;
            }
            Action::Write(w) => {
                db.write_path(&w)?;
            }
            Action::Remove(p) => {
                db.remove(&p)?;
            }
            Action::Read(p) => match db.get(&p) {
                Some(v) => println!("{v}"),
                None => match db.node(&p) {
                    Some(n) if n.is_scalar() => println!("{}", n.as_str().unwrap_or("")),
                    Some(n) => print!("{}", n.to_yaml()),
                    None => return Err(format!("{p}: not found").into()),
                },
            },
            Action::Query(e) => {
                for (path, n) in db.query(&e)? {
                    match n.as_str() {
                        Some(v) => println!("{path}: {v}"),
                        None => println!("{path}: <{:?}, {} children>", n.kind(), n.len()),
                    }
                }
            }
            Action::Json(p) => match db.to_json(&p) {
                Some(j) => println!("{}", serde_json::to_string_pretty(&j)?),
                None => return Err(format!("{p}: not found").into()),
            },
        }
    }

    if dump {
        print!("{}", db.dump("/").unwrap_or_default());
    }
    if validate {
        let issues = db.validate();
        for i in &issues {
            eprintln!("{i}");
        }
        if !issues.is_empty() {
            return Err(format!("{} validation issue(s)", issues.len()).into());
        }
    }
    Ok(())
}
