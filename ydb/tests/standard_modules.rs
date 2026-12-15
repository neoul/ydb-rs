//! The YANG modules kept in `docs/standards/yang/` (unmodified copies of the standards'
//! own modules) must load without warnings, and loading needs their imports.

use std::path::{Path, PathBuf};
use ydb::{Error, SchemaSet, Ydb};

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
    assert_eq!(n, 11, "the kept modules (docs/standards/README.md)");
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
        // The first `revision` statement starts a line; a description can contain the word.
        let first = text
            .lines()
            .find_map(|l| l.trim_start().strip_prefix("revision "))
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

fn interfaces_db() -> Ydb {
    let mut db = Ydb::new("t");
    db.add_yang_path(dir());
    for m in ["iana-if-type", "ietf-interfaces", "ietf-ip"] {
        db.load_yang_module(m).unwrap();
    }
    db
}

#[test]
fn the_interface_samples_of_protocol_mapping_are_valid_data() {
    let mut db = interfaces_db();
    db.write(
        "interfaces:\n  interface:\n    - name: eth0\n      type: iana-if-type:ethernetCsmacd\n      enabled: false\n      ietf-ip:ipv4:\n        mtu: 1500\n",
    )
    .unwrap();
    let issues = db.validate();
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(
        db.get("/interfaces/interface[name=eth0]/enabled")
            .as_deref(),
        Some("false")
    );
}

#[test]
fn an_interface_without_a_type_or_with_an_mtu_out_of_range_is_refused() {
    let mut db = interfaces_db();
    db.write("interfaces:\n  interface:\n    - name: eth1\n      enabled: true\n")
        .unwrap();
    let issues = db.validate();
    assert!(
        issues.iter().any(|i| i.to_string().contains("type")),
        "the mandatory leaf `type` is missing: {issues:?}"
    );
    let mut db = interfaces_db();
    assert!(db
        .write(
            "interfaces:\n  interface:\n    - name: eth0\n      type: iana-if-type:ethernetCsmacd\n      ietf-ip:ipv4:\n        mtu: 70000\n"
        )
        .is_err());
}

/// The subset of a schema goes to a peer as text and comes back as the same subset
/// (docs/peer-schema-design.md). The test prints the size and the time of each subset.
#[test]
fn the_subset_of_each_kept_module_survives_writing_and_reading() {
    let mut with_data = 0;
    for e in std::fs::read_dir(dir()).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".yang") {
            continue;
        }
        let s = loaded(&name);
        let start = std::time::Instant::now();
        let subset = s.subset("/**").unwrap();
        let took = start.elapsed();
        let text = subset.to_yaml();
        println!("{name}: {} bytes, {took:?}", text.len());
        let again = SchemaSet::from_subset(&ydb::Node::from_yaml(&text).unwrap())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(again.subset("/**").unwrap().to_yaml(), text, "{name}");
        with_data += usize::from(subset.get("nodes").is_some());
    }
    assert!(with_data >= 3, "modules with data nodes: {with_data}");
}

#[test]
fn the_subset_of_the_interfaces_refuses_what_the_modules_refuse() {
    let s = loaded("ietf-ip@2018-02-22.yang");
    let subset = s.subset("/interfaces/interface/*/mtu").unwrap();
    let small = subset.to_yaml().len();
    assert!(
        small < s.subset("/**").unwrap().to_yaml().len() / 4,
        "{small}"
    );
    let peer = SchemaSet::from_subset(&s.subset("/interfaces/**").unwrap()).unwrap();
    let check = |set: &SchemaSet, path: &str, yaml: &str| {
        let at = ydb::path::Path::parse(path).unwrap();
        let mut node = ydb::Node::from_yaml(yaml).unwrap();
        set.check_path(&at)
            .and_then(|()| set.annotate(&mut node, &at, true))
            .map_err(|e| e.to_string())
    };
    for (path, yaml) in [
        (
            "/interfaces/interface[name=eth0]/type",
            "iana-if-type:ethernetCsmacd",
        ),
        ("/interfaces/interface[name=eth0]/ipv4/mtu", "1500"),
        ("/interfaces/interface[name=eth0]/ipv4/mtu", "67"),
        (
            "/interfaces/interface[name=eth0]/ipv4/address[ip=192.0.2.1]/prefix-length",
            "24",
        ),
        (
            "/interfaces/interface[name=eth0]/ipv4/address[ip=192.0.2.1]/prefix-length",
            "33",
        ),
        (
            "/interfaces/interface[name=eth0]/ipv4/address[ip=192.0.2.999]/prefix-length",
            "24",
        ),
        ("/interfaces/interface[name=eth0]/enabled", "maybe"),
        ("/interfaces/interface[name=eth0]/type", "no-such-type"),
    ] {
        assert_eq!(
            check(&peer, path, yaml).is_ok(),
            check(&s, path, yaml).is_ok(),
            "{path} {yaml}"
        );
    }
    assert!(check(&peer, "/interfaces/interface[name=eth0]/ipv4/mtu", "67").is_err());
    assert!(check(&peer, "/interfaces/interface[name=eth0]/ipv4/mtu", "1500").is_ok());
}
