//! The YANG modules kept in `docs/yang/` (unmodified copies of the standards'
//! own modules) must load without warnings, and loading needs their imports.
//! The Broadband Forum modules in `docs/yang/bbf/` load too (docs/yang/README.md).

use std::path::{Path, PathBuf};
use ydb::{Error, SchemaSet, Ydb};

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/yang")
}

fn bbf_dir() -> PathBuf {
    dir().join("bbf")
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
    assert_eq!(n, 41, "the kept modules (docs/yang/README.md)");
}

#[test]
fn file_names_match_the_module_and_its_latest_revision() {
    let files = std::fs::read_dir(dir())
        .unwrap()
        .chain(std::fs::read_dir(bbf_dir()).unwrap());
    for e in files.flatten() {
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
            .map(|t| t.trim_matches(|c| c == '"' || c == '\'' || c == ';' || c == '{'))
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
fn ietf_restconf_defines_two_yang_data_templates() {
    let s = loaded("ietf-restconf@2017-01-26.yang");
    let names: Vec<&str> = s.structures().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, ["yang-api", "yang-errors"]);
    // RFC 8040 §8: each gives exactly one container.
    let api = s.structure_schema("ietf-restconf", "yang-api").unwrap();
    assert_eq!(api.roots().len(), 1);
    assert_eq!(api.roots()[0].name, "restconf");
    assert!(
        s.roots().is_empty(),
        "a yang-data template is not data of the datastore"
    );
}

#[test]
fn ietf_yang_structure_ext_loads_without_structures() {
    let s = loaded("ietf-yang-structure-ext@2020-06-17.yang");
    assert!(s.structures().is_empty());
    assert!(loaded("ietf-interfaces@2018-02-20.yang")
        .structures()
        .is_empty());
}

#[test]
fn ietf_origin_defines_the_annotation_origin() {
    let s = loaded("ietf-origin@2018-02-14.yang");
    let a = s
        .annotations()
        .iter()
        .find(|a| a.name == "origin")
        .expect("origin");
    assert_eq!(a.module, "ietf-origin");
    assert_eq!(a.ty.base, ydb::LeafType::Identityref);
    assert!(loaded("ietf-interfaces@2018-02-20.yang")
        .annotations()
        .is_empty());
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

/// Loads a module of `docs/yang/bbf/` with the standard modules on the search path.
fn bbf(name: &str) -> Result<SchemaSet, Error> {
    let mut s = SchemaSet::new();
    s.add_search_path(dir());
    s.add_search_path(bbf_dir());
    s.load_file(bbf_dir().join(name)).map(|_| s)
}

/// Each BBF module loads without warnings.
#[test]
fn each_bbf_module_loads_without_warnings() {
    let (mut ok, mut failed) = (0, Vec::new());
    for e in std::fs::read_dir(bbf_dir()).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".yang") {
            continue;
        }
        match bbf(&name) {
            Ok(s) => {
                assert!(s.warnings().is_empty(), "{name}: {:?}", s.warnings());
                ok += 1;
            }
            Err(_) => failed.push(name),
        }
    }
    assert_eq!(ok, 410);
    assert_eq!(failed, ["bbf-eth-oam-interfaces@2024-11-11.yang"]);
}

/// `itut-eth-oam` (ITU-T G.8052.1) is not in a public repository, so the one module
/// that imports it is refused (docs/yang/README.md).
#[test]
fn the_bbf_module_that_imports_itut_eth_oam_is_refused() {
    let e = bbf("bbf-eth-oam-interfaces@2024-11-11.yang").unwrap_err();
    assert!(
        matches!(&e, Error::ModuleNotFound { name, .. } if name == "itut-eth-oam"),
        "{e}"
    );
}

fn xpon_db() -> Ydb {
    let mut db = Ydb::new("t");
    db.add_yang_path(dir());
    db.add_yang_path(bbf_dir());
    for m in ["iana-if-type", "ietf-interfaces", "bbf-xpon"] {
        db.load_yang_module(m).unwrap();
    }
    db
}

#[test]
fn a_gpon_channel_termination_is_valid_data() {
    let mut db = xpon_db();
    db.write(
        "interfaces:\n  interface:\n    - name: ct1\n      type: bbf-xpon-if-type:channel-termination\n      bbf-xpon:channel-termination:\n        channel-termination-type: bbf-xpon-types:gpon\n",
    )
    .unwrap();
    let issues = db.validate();
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn a_channel_termination_without_its_type_or_on_another_interface_is_refused() {
    let mut db = xpon_db();
    db.write(
        "interfaces:\n  interface:\n    - name: ct1\n      type: bbf-xpon-if-type:channel-termination\n      bbf-xpon:channel-termination:\n        meant-for-type-b-primary-role: true\n",
    )
    .unwrap();
    let issues = db.validate();
    assert!(
        issues
            .iter()
            .any(|i| i.to_string().contains("channel-termination-type")),
        "the mandatory leaf is missing: {issues:?}"
    );
    let mut db = xpon_db();
    db.write(
        "interfaces:\n  interface:\n    - name: eth0\n      type: iana-if-type:ethernetCsmacd\n      bbf-xpon:channel-termination:\n        channel-termination-type: bbf-xpon-types:gpon\n",
    )
    .unwrap();
    let issues = db.validate();
    assert!(
        issues
            .iter()
            .any(|i| i.message.contains("`when derived-from-or-self(if:type")),
        "the `when` of the augment is false: {issues:?}"
    );
}
