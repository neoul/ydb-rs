//! cargo run -p ydb --example basic
use std::ops::ControlFlow;

use serde::{Deserialize, Serialize};
use ydb::{WalkOptions, Ydb};

#[derive(Debug, Serialize, Deserialize)]
struct Fan {
    admin: bool,
    speed: u32,
}

fn main() -> ydb::Result<()> {
    let mut db = Ydb::new("system");

    // Print every change below .system as it happens.
    db.on_write(".system", |_, c| println!("  {c}"))?;

    // YAML in, like libydb's ydb_write().
    db.write("system:\n  hostname: my-machine\n  fan:\n    - {admin: true, speed: 100}\n")?;

    // Typed values through serde.
    db.write_value(
        ".system.fan[+]",
        &Fan {
            admin: false,
            speed: 50,
        },
    )?;
    let fans: Vec<Fan> = db.read(".system.fan")?;
    println!("fans: {fans:?}");

    // Slash paths and yq paths, wildcards and filters.
    db.set("/system/fan/0/speed", "120")?;
    db.set(".system.fan[] | select(.admin == false) | .speed", "0")?;
    for (path, node) in db.query("..speed")? {
        println!("{path} = {}", node.as_str().unwrap_or(""));
    }

    // Data produced on demand.
    let mut rx = 0;
    db.on_read("/stats", move |_| {
        rx += 1;
        Some(format!("rx: {rx}\n"))
    })?;
    println!("rx = {:?}", db.get(".stats.rx"));

    // Walk every value.
    db.walk(
        "/",
        WalkOptions {
            value_only: true,
            ..Default::default()
        },
        |p, n| {
            println!("  {p}: {}", n.as_str().unwrap_or(""));
            ControlFlow::Continue(())
        },
    )?;

    print!("{}", db.dump("/").unwrap_or_default());
    Ok(())
}
