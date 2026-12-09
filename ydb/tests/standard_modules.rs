//! The YANG modules kept in `docs/standards/yang/` (unmodified copies of the standards'
//! own modules) must load without warnings, and loading needs their imports.

use std::path::{Path, PathBuf};
use ydb::{Error, SchemaSet};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/standards/yang")
}

fn file(name: &str) -> PathBuf {
    dir().join(name)
}

fn loaded(name: &str) -> SchemaSet {
    let mut s = SchemaSet::new();
    s.add_search_path(dir());
    s.load_file(file(name))
        .unwrap_or_else(|e| panic!("{name}: {e}"));
    assert!(s.warnings().is_empty(), "{name}: {:?}", s.warnings());
    s
}

#[test]
fn every_kept_module_loads_without_warnings() {
    let mut n = 0;
    for e in std::fs::read_dir(dir()).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.ends_with(".yang") {
            loaded(&name);
            n += 1;
        }
    }
    assert_eq!(n, 8, "the kept modules (docs/standards/README.md)");
}

#[test]
fn file_names_match_the_module_and_its_latest_revision() {
    for e in std::fs::read_dir(dir()).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".yang") else {
            continue;
        };
        let (module, rev) = stem.split_once('@').expect("name@revision.yang");
        let text = std::fs::read_to_string(e.path()).unwrap();
        assert!(
            text.contains(&format!("module {module} {{")),
            "{name}: module statement"
        );
        let first = text
            .split("revision ")
            .nth(1)
            .and_then(|t| t.split_whitespace().next())
            .unwrap();
        assert_eq!(first, rev, "{name}: revision");
    }
}

#[test]
fn the_nmda_modules_define_the_datastore_identities_and_the_origin_annotation() {
    let s = loaded("ietf-datastores@2018-02-14.yang");
    assert!(s.modules().iter().any(|m| m.name == "ietf-datastores"));
    let mut s = loaded("ietf-origin@2018-02-14.yang");
    s.load_module("ietf-yang-metadata").unwrap();
    assert!(s.modules().iter().any(|m| m.name == "ietf-origin"));
}

#[test]
fn a_module_whose_import_is_not_on_the_search_path_is_refused() {
    // `load_file` searches the file's own directory, so copy the file alone.
    let alone = Path::new(env!("CARGO_TARGET_TMPDIR")).join("standard_modules_alone");
    std::fs::create_dir_all(&alone).unwrap();
    let copy = alone.join("ietf-netconf@2011-06-01.yang");
    std::fs::copy(file("ietf-netconf@2011-06-01.yang"), &copy).unwrap();
    let e = SchemaSet::new().load_file(&copy).unwrap_err();
    assert!(
        matches!(&e, Error::ModuleNotFound { name, .. } if name == "ietf-inet-types"),
        "{e}"
    );
}
