//! cargo run --release -p ydb --example yangcheck -- DIR [EXTRA_SEARCH_DIR...]
//! Loads every .yang file in DIR on its own and reports errors and warnings.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = &args[0];
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "yang"))
        .collect();
    files.sort();
    let (mut ok, mut failed, mut warned) = (0, 0, 0);
    let mut kinds = std::collections::BTreeMap::<String, usize>::new();
    let t = std::time::Instant::now();
    for f in &files {
        let mut s = ydb::SchemaSet::new();
        for extra in &args[1..] {
            s.add_search_path(extra);
        }
        match s.load_file(f) {
            Ok(_) => {
                ok += 1;
                if !s.warnings().is_empty() {
                    warned += 1;
                    for w in s.warnings() {
                        let k = w
                            .split(": ")
                            .nth(1)
                            .unwrap_or(w)
                            .split('`')
                            .next()
                            .unwrap_or("")
                            .to_string();
                        *kinds.entry(k).or_default() += 1;
                        if std::env::var("V").is_ok() {
                            println!("  W {w}");
                        }
                    }
                }
            }
            Err(e) => {
                failed += 1;
                println!("FAIL {}: {e}", f.display());
            }
        }
    }
    println!(
        "{} files: {ok} ok ({warned} with warnings), {failed} failed in {:?}",
        files.len(),
        t.elapsed()
    );
    for (k, n) in kinds {
        println!("  {n:5}  {k}");
    }
}
