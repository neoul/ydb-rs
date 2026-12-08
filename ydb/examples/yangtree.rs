//! cargo run -p ydb --example yangtree -- FILE.yang [SEARCH_DIR...]
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let mut s = ydb::SchemaSet::new();
    s.set_lenient_schema(true);
    for d in &a[1..] {
        s.add_search_path(d);
    }
    s.load_file(&a[0]).unwrap();
    print!("{}", s.tree());
    for w in s.warnings() {
        eprintln!("warning: {w}");
    }
}
