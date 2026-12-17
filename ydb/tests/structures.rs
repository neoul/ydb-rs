//! YANG data structures: `sx:structure` and `sx:augment-structure` (RFC 8791) and
//! `rc:yang-data` (RFC 8040 §8). A structure is not data of the datastore. Its schema
//! (`SchemaSet::structure_schema`) has the nodes of the structure as its top-level
//! nodes, because the XPath document root is the extension statement.

use std::path::{Path, PathBuf};
use ydb::{SchemaSet, StructureKind, Ydb};

const SX: &str = "import ietf-yang-structure-ext { prefix sx; }";
const RC: &str = "import ietf-restconf { prefix rc; }";

fn module(name: &str, imports: &str, body: &str) -> String {
    format!(
        "module {name} {{\n  yang-version 1.1;\n  namespace \"urn:{name}\";\n  prefix {name};\n  {imports}\n{body}\n}}\n"
    )
}

fn standard() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/yang")
}

/// A schema of the modules `files` (name, text), the first one loaded.
fn try_load(test: &str, files: &[(&str, String)]) -> Result<SchemaSet, String> {
    let d = std::env::temp_dir().join(format!("ydb-sx-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    for (n, text) in files {
        std::fs::write(d.join(format!("{n}.yang")), text).unwrap();
    }
    let mut s = SchemaSet::new();
    s.add_search_path(standard());
    s.add_search_path(&d);
    for (n, _) in files.iter().rev() {
        s.load_file(d.join(format!("{n}.yang")))
            .map_err(|e| e.to_string())?;
    }
    Ok(s)
}

fn load(test: &str, files: &[(&str, String)]) -> SchemaSet {
    let s = try_load(test, files).unwrap_or_else(|e| panic!("{e}"));
    assert!(s.warnings().is_empty(), "{:?}", s.warnings());
    s
}

fn db_of(s: SchemaSet) -> Ydb {
    let mut db = Ydb::new("t");
    db.set_schema(s);
    db
}

const MSG: &str = r#"
  container data { leaf top { type string; } }
  sx:structure message {
    typedef small { type uint8 { range "0..9"; } }
    leaf code { type small; mandatory true; }
    leaf state { type string; config false; }
    list item { leaf v { type string; } }
    leaf first { type string; must "/code > 0"; }
  }"#;

#[test]
fn a_structure_is_compiled_beside_the_data() {
    let s = load("compiled", &[("m", module("m", SX, MSG))]);
    let names: Vec<&str> = s.roots().iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["data"], "a structure is not data of the datastore");
    let [t] = s.structures() else {
        panic!("{:?}", s.structures().len())
    };
    assert_eq!((t.module.as_str(), t.name.as_str()), ("m", "message"));
    assert_eq!(t.kind, StructureKind::Structure);
    let schema = s.structure_schema("m", "message").unwrap();
    let names: Vec<&str> = schema.roots().iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["code", "state", "item", "first"]);
    // RFC 8791 §4: `config` is ignored, and a list needs no key.
    assert!(schema.roots().iter().all(|n| n.config), "config is ignored");
    assert!(s.structure_schema("m", "nothere").is_none());
    assert!(s.structure_schema("x", "message").is_none());
}

#[test]
fn the_data_of_a_structure_is_checked_with_its_schema() {
    let s = load("checked", &[("m", module("m", SX, MSG))]);
    let mut db = db_of(s.structure_schema("m", "message").unwrap());
    // The local typedef of the structure applies.
    assert!(db.write("code: 12").is_err(), "12 is out of the range 0..9");
    db.write("code: 3\nfirst: a\nitem: [{v: x}, {v: y}]")
        .unwrap();
    assert!(db.validate().is_empty(), "{:?}", db.validate());
    // `/code` is the `code` of the structure: the XPath root is the structure.
    db.write("code: 0").unwrap();
    let issues = db.validate();
    assert!(
        issues.iter().any(|i| i.message.contains("/code > 0")),
        "{issues:?}"
    );
    // `mandatory` is checked in the structure.
    let mut db = db_of(s.structure_schema("m", "message").unwrap());
    db.write("first: a").unwrap();
    let issues = db.validate();
    assert!(
        issues.iter().any(|i| i.message.contains("code")),
        "{issues:?}"
    );
}

#[test]
fn a_must_of_the_structure_itself_only_warns() {
    let body = "  sx:structure s {\n    must \"count(a) = 1\";\n    leaf a { type string; }\n  }";
    let s = try_load("must", &[("m", module("m", SX, body))]).unwrap();
    let [w] = s.warnings() else {
        panic!("{:?}", s.warnings())
    };
    assert_eq!(w.kind, ydb::WarningKind::StructureMustNotEnforced);
    assert_eq!(w.kind.class(), ydb::WarningClass::NotEnforced);
    // Without it, no warning.
    let body = "  sx:structure s { leaf a { type string; } }";
    assert!(try_load("must-none", &[("m", module("m", SX, body))])
        .unwrap()
        .warnings()
        .is_empty());
}

#[test]
fn if_feature_applies_in_a_structure_and_not_in_yang_data() {
    let body = r#"
  feature f;
  sx:structure s { leaf a { if-feature f; type string; } leaf b { type string; } }
  rc:yang-data y { container c { leaf a { if-feature f; type string; } } }"#;
    let mut s = load(
        "features",
        &[("m", module("m", &format!("{SX}\n  {RC}"), body))],
    );
    s.set_features("m", &[]).unwrap();
    let names = |s: &SchemaSet, n: &str| -> Vec<String> {
        let t = s.structure_schema("m", n).unwrap();
        let nodes = if n == "y" {
            t.roots()[0].children.clone()
        } else {
            t.roots().to_vec()
        };
        nodes.iter().map(|n| n.name.clone()).collect()
    };
    assert_eq!(names(&s, "s"), ["b"]);
    // RFC 8040 §8: the if-feature-stmt is ignored in yang-data.
    assert_eq!(names(&s, "y"), ["a"]);
}

#[test]
fn yang_data_gives_exactly_one_container() {
    let ok =
        "  rc:yang-data y { uses g; }\n  grouping g { container c { leaf a { type string; } } }";
    let s = load("one", &[("m", module("m", RC, ok))]);
    assert_eq!(s.structures()[0].kind, StructureKind::YangData);
    assert_eq!(s.structure_schema("m", "y").unwrap().roots()[0].name, "c");
    for (i, bad) in [
        "  rc:yang-data y { container c; container d; }",
        "  rc:yang-data y { leaf a { type string; } }",
    ]
    .into_iter()
    .enumerate()
    {
        let e = try_load(&format!("one-bad-{i}"), &[("m", module("m", RC, bad))]).unwrap_err();
        assert!(e.contains("exactly one container"), "{e}");
        // A lenient load keeps the module and gives the warning.
        let d = std::env::temp_dir().join(format!("ydb-sx-{}-one-bad-{i}", std::process::id()));
        let mut l = SchemaSet::new();
        l.set_lenient_schema(true);
        l.add_search_path(standard());
        l.load_file(d.join("m.yang")).unwrap();
        assert_eq!(l.warnings()[0].kind, ydb::WarningKind::InvalidStructure);
    }
}

#[test]
fn a_structure_name_is_unique_among_the_top_level_names() {
    for (i, bad) in [
        "  container x;\n  sx:structure x { leaf a { type string; } }",
        "  sx:structure x { leaf a { type string; } }\n  sx:structure x { leaf b { type string; } }",
    ]
    .into_iter()
    .enumerate()
    {
        let e = try_load(&format!("unique-{i}"), &[("m", module("m", SX, bad))]).unwrap_err();
        assert!(e.contains("`x`"), "{e}");
    }
    // The same name in two modules is two structures.
    let a = module("a", SX, "  sx:structure x { leaf a { type string; } }");
    let b = module(
        "b",
        &format!("{SX}\n  import a {{ prefix a; }}"),
        "  sx:structure x { leaf b { type string; } }",
    );
    let s = load("unique-ok", &[("b", b), ("a", a)]);
    assert_eq!(s.structures().len(), 2);
}

#[test]
fn identities_in_yang_data_are_those_of_the_module_and_its_imports() {
    let base = module(
        "base",
        "",
        "  identity root;\n  identity mine { base root; }",
    );
    let other = module(
        "other",
        "import base { prefix b; }",
        "  identity theirs { base b:root; }",
    );
    let body = "  sx:structure s { leaf r { type identityref { base b:root; } } }
  rc:yang-data y { container c { leaf r { type identityref { base b:root; } } } }";
    let m = module(
        "m",
        &format!("{SX}\n  {RC}\n  import base {{ prefix b; }}"),
        body,
    );
    let s = load("idents", &[("m", m), ("other", other), ("base", base)]);
    let mut y = db_of(s.structure_schema("m", "y").unwrap());
    y.write("c: {r: \"base:mine\"}").unwrap();
    // RFC 8040 §8: `other` is not imported by `m`, so its identity is not available.
    assert!(y.write("c: {r: \"other:theirs\"}").is_err());
    // A structure of RFC 8791 has no such limit.
    let mut sx = db_of(s.structure_schema("m", "s").unwrap());
    sx.write("r: \"other:theirs\"").unwrap();
}

#[test]
fn augment_structure_adds_nodes_to_a_structure_of_another_module() {
    let foo = module(
        "foo",
        SX,
        "  sx:structure foo-data { container foo-con { leaf a { type string; } } }",
    );
    let bar = module(
        "bar",
        &format!("{SX}\n  import foo {{ prefix foo; }}"),
        "  sx:augment-structure /foo:foo-data/foo:foo-con {\n    leaf add-leaf1 { type int32; }\n  }",
    );
    let s = load("augment", &[("bar", bar), ("foo", foo)]);
    let t = s.structure_schema("foo", "foo-data").unwrap();
    let con = &t.roots()[0];
    let names: Vec<(&str, &str)> = con
        .children
        .iter()
        .map(|n| (n.module.as_str(), n.name.as_str()))
        .collect();
    assert_eq!(names, [("foo", "a"), ("bar", "add-leaf1")]);
    let mut db = db_of(t);
    db.write("foo-con: {a: x, \"bar:add-leaf1\": 7}").unwrap();
    assert!(db.write("foo-con: {\"bar:add-leaf1\": seven}").is_err());
}

#[test]
fn augment_structure_of_a_missing_target_fails_a_strict_load() {
    let foo = module("foo", SX, "  sx:structure foo-data { container foo-con; }");
    for (i, path) in ["/foo:nothere", "/foo:foo-data/foo:nothere"]
        .iter()
        .enumerate()
    {
        let bar = module(
            "bar",
            &format!("{SX}\n  import foo {{ prefix foo; }}"),
            &format!("  sx:augment-structure {path} {{ leaf l {{ type int32; }} }}"),
        );
        let e = try_load(
            &format!("augment-bad-{i}"),
            &[("bar", bar), ("foo", foo.clone())],
        )
        .unwrap_err();
        assert!(e.contains("not found"), "{e}");
    }
}

#[test]
fn an_extension_of_another_module_is_not_a_structure() {
    let ext = module(
        "ext",
        "",
        "  extension structure { argument name; }\n  extension yang-data { argument name; }",
    );
    let m = module(
        "m",
        "import ext { prefix e; }",
        "  e:structure s { leaf a { type string; } }\n  e:yang-data y { container c; }",
    );
    let s = load("other-ext", &[("m", m), ("ext", ext)]);
    assert!(s.structures().is_empty());
}

#[test]
fn a_status_reference_in_a_structure_is_checked() {
    let bad = "  typedef old { type string; status obsolete; }\n  sx:structure s { leaf a { type old; } }";
    let e = try_load("status-bad", &[("m", module("m", SX, bad))]).unwrap_err();
    assert!(e.contains("old"), "{e}");
    let ok = "  typedef old { type string; status obsolete; }\n  sx:structure s { status obsolete; leaf a { type old; } }";
    load("status-ok", &[("m", module("m", SX, ok))]);
}

#[test]
fn augment_structure_of_a_yang_data_is_refused() {
    // RFC 8791 §4: `sx:augment-structure` names a structure, not an
    // `rc:yang-data` (RFC 8040 §8).
    let foo = module(
        "foo",
        RC,
        "  rc:yang-data foo-data { container foo-con { leaf a { type string; } } }",
    );
    let bar = module(
        "bar",
        &format!("{SX}\n  import foo {{ prefix foo; }}"),
        "  sx:augment-structure /foo:foo-data { container extra; }",
    );
    let e = try_load("augment-yang-data", &[("bar", bar), ("foo", foo)]).unwrap_err();
    assert!(e.contains("yang-data"), "{e}");
}
