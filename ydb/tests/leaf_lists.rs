//! The values of a leaf-list (docs/leaf-list-design.md, RFC 7950 §7.7).

use std::sync::atomic::{AtomicU32, Ordering};
use ydb::{Edit, SchemaSet, Store, Yangdb, Ydb};

const M11: &str = "module m { yang-version 1.1; namespace 'u:m'; prefix m; revision 2026-01-01;
  container c {
    leaf-list sys { type string; }
    leaf-list usr { type string; ordered-by user; }
    leaf-list st { type uint8; config false; }
    leaf-list num { type uint8; }
  } }";
const M10: &str = "module o { namespace 'u:o'; prefix o; revision 2026-01-01;
  container c { leaf-list st { type uint8; config false; } } }";

/// The schema of `module`. The tests run at the same time, so each has its own directory.
fn schema(module: &str) -> SchemaSet {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("ydb-leaf-lists-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("m.yang");
    std::fs::write(&file, module).unwrap();
    let mut set = SchemaSet::new();
    set.load_file(&file).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    set
}

fn with(module: &str) -> Ydb {
    let mut db = Ydb::new("t");
    db.set_schema(schema(module));
    db
}

fn values(db: &mut Ydb, path: &str) -> Vec<String> {
    let all = db.node(path).map(|n| {
        let texts = n.children().filter_map(|(_, v)| v.as_str());
        texts.map(str::to_owned).collect()
    });
    all.unwrap_or_default()
}

#[test]
fn a_write_cannot_change_a_value_of_the_configuration() {
    let mut db = with(M11);
    for list in ["sys", "usr"] {
        let at = |step: &str| format!("/c/{list}{step}");
        db.write(&format!("c: {{{list}: [x, y]}}")).unwrap();
        // also if the new value is not there yet
        for (step, value) in [
            ("[1]", "x"),
            ("[1]", "z"),
            ("/0", "z"),
            ("[.=x]", "y"),
            ("[-1]", "z"),
        ] {
            let e = db.set(&at(step), value).unwrap_err();
            assert!(e.to_string().contains("cannot change"), "{list}{step}: {e}");
        }
        assert_eq!(values(&mut db, &at("")), ["x", "y"]);
        // the same value, no value, and a new entry
        for (step, value) in [
            ("[1]", "y"),
            ("[.=x]", "x"),
            ("[.=x]", ""),
            ("[.=z]", "z"),
            ("[+]", "w"),
            ("[+]", "x"),
        ] {
            db.set(&at(step), value).unwrap();
        }
        assert_eq!(values(&mut db, &at("")), ["x", "y", "z", "w"]);
        // the name and the value of a new entry are the same
        assert!(db.set(&at("[.=n]"), "other").is_err());
        assert_eq!(values(&mut db, &at("")), ["x", "y", "z", "w"]);
        // a read and a removal at a position stay
        assert_eq!(db.get(&at("[1]")).as_deref(), Some("y"));
        assert_eq!(db.remove(&at("[0]")).unwrap(), 1);
        assert_eq!(values(&mut db, &at("")), ["y", "z", "w"]);
    }
}

#[test]
fn a_value_of_the_configuration_is_there_one_time() {
    let mut db = with(M11);
    db.write("c: {sys: [b, a, b]}").unwrap();
    assert_eq!(values(&mut db, "/c/sys"), ["b", "a"]);
    db.write("c: {sys: [a, c]}").unwrap();
    assert_eq!(values(&mut db, "/c/sys"), ["b", "a", "c"]);
    // the tag of a leaf-list that repeats values does not help
    db.write("c: {usr: !ydb!multi-leaf-list [b, b]}").unwrap();
    assert_eq!(values(&mut db, "/c/usr"), ["b"]);
}

#[test]
fn state_can_have_a_value_more_than_one_time() {
    let mut db = with(M11);
    db.write("c: {st: [10, 20, 10]}").unwrap();
    assert_eq!(values(&mut db, "/c/st"), ["10", "20", "10"]);
    assert!(db.validate().is_empty());
    // the same merge changes nothing, and a merge with more of a value adds it
    for more in ["[10, 20, 10]", "[10]", "[20, 10]"] {
        db.write(&format!("c: {{st: {more}}}")).unwrap();
        assert_eq!(values(&mut db, "/c/st"), ["10", "20", "10"]);
    }
    db.write("c: {st: [10, 10, 10, 30]}").unwrap();
    assert_eq!(values(&mut db, "/c/st"), ["10", "20", "10", "10", "30"]);
    // a write at an entry
    db.set("/c/st[1]", "10").unwrap();
    db.set("/c/st[.=30]", "").unwrap();
    db.set("/c/st[.=30]", "30").unwrap();
    db.set("/c/st[+]", "30").unwrap();
    assert_eq!(
        values(&mut db, "/c/st"),
        ["10", "10", "10", "10", "30", "30"]
    );
    // a removal takes one
    db.remove("/c/st[.=30]").unwrap();
    assert_eq!(values(&mut db, "/c/st"), ["10", "10", "10", "10", "30"]);
    assert!(db.set("/c/st[0]", "300").is_err());
}

#[test]
fn state_of_a_yang_1_0_module_has_a_value_one_time() {
    let mut db = with(M10);
    db.write("c: {st: [1, 2, 1]}").unwrap();
    assert_eq!(values(&mut db, "/c/st"), ["1", "2"]);
}

#[test]
fn state_keeps_its_values_in_each_encoding_and_in_yaml() {
    let mut db = with(M11);
    db.write("c: {st: [10, 20, 10]}").unwrap();
    let (json, xml, cbor) = (
        db.encode_json("/c").unwrap(),
        db.encode_xml("/c").unwrap(),
        db.encode_cbor("/c").unwrap(),
    );
    let yaml = db.dump("/").unwrap();
    let mut others: Vec<Ydb> = (0..3).map(|_| with(M11)).collect();
    others[0].decode_json("/c", &json).unwrap();
    others[1].decode_xml("/c", &xml).unwrap();
    others[2].decode_cbor("/c", &cbor).unwrap();
    // the YAML has the tag, so a tree without a schema keeps the values
    let mut plain = Ydb::new("plain");
    plain.write(&yaml).unwrap();
    plain.write("c: {st: [10, 20, 10]}").unwrap();
    others.push(plain);
    for db in &mut others {
        assert_eq!(values(db, "/c/st"), ["10", "20", "10"]);
    }
}

#[test]
fn the_check_tells_a_value_that_is_two_times_in_the_configuration() {
    let mut db = Ydb::new("t");
    db.write("c: {num: [1, 2, 1], st: [1, 1]}").unwrap();
    db.set_schema(schema(M11));
    let issues = db.validate();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].path.to_string(), ".c.num[2]", "{issues:?}");
    assert_eq!(issues[0].error_tag, "operation-failed");
    db.remove("/c/num[2]").unwrap();
    assert!(db.validate().is_empty());
}

#[test]
fn without_a_schema_a_leaf_list_takes_each_write() {
    let mut db = Ydb::new("t");
    db.write("l: !ydb!leaf-list [x, y]").unwrap();
    db.set("/l[1]", "z").unwrap();
    assert_eq!(values(&mut db, "/l"), ["x", "z"]);
}

#[test]
fn a_replace_at_a_value_keeps_its_place() {
    let mut db = Yangdb::new(|| schema(M11));
    let mut apply = |edits: &[Edit]| db.apply("s", Store::Running, edits).map(|_| ());
    apply(&[Edit::merge("/c", "{usr: [x, y, z]}")]).unwrap();
    apply(&[Edit::replace("/c/usr[.=y]", "y")]).unwrap();
    assert!(apply(&[Edit::replace("/c/usr[1]", "x")]).is_err());
    assert!(apply(&[Edit::replace("/c/usr[.=y]", "q")]).is_err());
    // another value is another entry
    apply(&[Edit::remove("/c/usr[.=x]"), Edit::merge("/c/usr[.=q]", "q")]).unwrap();
    let all = db.root(Store::Running).at("/c/usr").unwrap().clone();
    let all: Vec<_> = all.children().filter_map(|(_, v)| v.as_str()).collect();
    assert_eq!(all, ["y", "z", "q"]);
}

#[test]
fn the_subset_of_a_schema_tells_which_leaf_list_can_repeat_a_value() {
    for (module, count) in [(M11, 1), (M10, 0)] {
        let subset = schema(module).subset("/**").unwrap();
        let text = subset.to_yaml();
        assert_eq!(text.matches("repeats: true").count(), count, "{text}");
        let mut db = Ydb::new("t");
        db.set_schema(SchemaSet::from_subset(&subset).unwrap());
        db.write("c: {st: [1, 1]}").unwrap();
        assert_eq!(values(&mut db, "/c/st").len(), 1 + count);
    }
}

#[test]
fn an_operation_can_have_a_value_more_than_one_time() {
    let module = |version: &str| {
        format!(
            "module p {{ {version} namespace 'u:p'; prefix p; rpc ping {{
              input {{ leaf-list hop {{ type string; }} }}
              output {{ leaf-list ms {{ type uint8; }} }} }} }}"
        )
    };
    let db = with(&module("yang-version 1.1;"));
    let input = |db: &Ydb| db.validate_input("/ping", "hop: [a, a]").unwrap();
    assert!(input(&db).is_empty(), "{:?}", input(&db));
    assert!(db
        .validate_output("/ping", "ms: [1, 1]")
        .unwrap()
        .is_empty());
    // YANG 1.0 has no such exception (RFC 6020 §7.7)
    assert_eq!(input(&with(&module(""))).len(), 1);
}

#[test]
fn a_delete_marker_at_a_value_deletes_it() {
    for path in ["/c/sys[.=x]", "/c/sys[0]"] {
        let mut db = with(M11);
        db.write("c: {sys: [x, y]}").unwrap();
        db.write_at(path, "!ydb!delete").unwrap();
        assert_eq!(values(&mut db, "/c/sys"), ["y"], "{path}");
    }
}

#[test]
fn a_replace_at_a_value_removes_its_annotations() {
    const ANN: &str = "module ann { yang-version 1.1; namespace 'u:a'; prefix a;
      import ietf-yang-metadata { prefix md; }
      md:annotation count { type uint8; } }";
    let dir = std::env::temp_dir().join(format!("ydb-leaf-lists-ann-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("m.yang"), M11).unwrap();
    std::fs::write(dir.join("ann.yang"), ANN).unwrap();
    let from = dir.clone();
    let mut db = Yangdb::new(move || {
        let mut set = SchemaSet::new();
        set.add_search_path(concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/yang"));
        set.load_file(from.join("m.yang")).unwrap();
        set.load_file(from.join("ann.yang")).unwrap();
        set
    });
    std::fs::remove_dir_all(&dir).unwrap();
    let written = "{usr: [x, y], '@usr': [{ann:count: 7}, {ann:count: 8}]}";
    let mut apply = |edit: Edit| db.apply("s", Store::Running, &[edit]).map(|_| ());
    apply(Edit::merge("/c", written)).unwrap();
    apply(Edit::merge("/c/usr[.=y]", "y")).unwrap();
    apply(Edit::replace("/c/usr[.=x]", "x")).unwrap();
    let text = db.root(Store::Running).with_metadata_keys().to_yaml();
    assert!(
        !text.contains("count: 7") && text.contains("count: 8"),
        "{text}"
    );
}
