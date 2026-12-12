//! What a schema error says as data (docs/error-detail-design.md, RFC 7950 §15).

use ydb::{Error, Ydb};

const MODULE: &str = "module e { yang-version 1.1; namespace urn:e; prefix e;
  typedef small { type uint8 { range 0..9 { error-app-tag too-big-for-small;
    error-message \"a small number is at most 9\"; } } }
  container c {
    leaf n { type small; }
    leaf s { type string { length 1..3 { error-app-tag bad-length; }
      pattern \"[a-z]*\" { error-app-tag bad-letters; } } }
    leaf plain { type uint8; }
    leaf low { type uint8; }
    leaf high { type uint8; must \". >= ../low\"; }
    leaf own { type uint8; must \". > 0\" { error-app-tag not-zero; error-message \"not zero\"; } }
    leaf w { when \"../plain = 1\"; type string; }
    leaf-list tag { type string; min-elements 1; max-elements 2; }
    list port { key name; unique addr; leaf name { type string; } leaf addr { type string; }
      leaf speed { type uint32; mandatory true; } }
    leaf uplink { type leafref { path '/c/port/name'; } }
    choice media { mandatory true; leaf copper { type string; } leaf fiber { type string; } }
  } }";

fn db() -> Ydb {
    let dir = std::env::temp_dir().join(format!(
        "ydb-error-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("e.yang"), MODULE).unwrap();
    let mut db = Ydb::new("d");
    db.load_yang(dir.join("e.yang")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    db
}

const GOOD: &str = "c: {tag: [a], copper: x, port: [{name: p, addr: a, speed: 1}]}";

/// (tag, app tag, path) of the first problem of `yaml`, written or validated.
fn problem(yaml: &str) -> (String, String, String, String) {
    let mut db = db();
    if let Err(e) = db.write(yaml) {
        assert!(matches!(e, Error::Constraint(_)), "{yaml}: {e:?}");
        return (
            e.error_tag().unwrap().into(),
            e.error_app_tag().unwrap_or("").into(),
            e.error_path().unwrap(),
            e.to_string(),
        );
    }
    let issues = db.validate();
    let i = issues
        .first()
        .unwrap_or_else(|| panic!("{yaml}: no problem"));
    (
        i.error_tag.into(),
        i.error_app_tag.clone().unwrap_or_default(),
        i.path.to_slash(),
        i.to_string(),
    )
}

#[test]
fn good_data_has_no_problem() {
    let mut db = db();
    db.write(GOOD).unwrap();
    assert_eq!(db.validate(), []);
}

#[test]
fn each_failure_has_its_tag_app_tag_and_path() {
    let base = |more: &str| format!("c: {{tag: [a], copper: x, {more}}}");
    let cases = [
        (base("plain: 999"), "invalid-value", "", "/c/plain"),
        (base("n: 10"), "invalid-value", "too-big-for-small", "/c/n"),
        (base("s: abcd"), "invalid-value", "bad-length", "/c/s"),
        (base("s: A"), "invalid-value", "bad-letters", "/c/s"),
        (base("nope: 1"), "unknown-element", "", "/c/nope"),
        ("c: 5".into(), "bad-element", "", "/c"),
        (
            base("port: [{name: p}]"),
            "data-missing",
            "",
            "/c/port[name=p]/speed",
        ),
        (
            base("low: 5, high: 4"),
            "operation-failed",
            "must-violation",
            "/c/high",
        ),
        (base("own: 0"), "operation-failed", "not-zero", "/c/own"),
        (base("w: z"), "unknown-element", "", "/c/w"),
        (
            "c: {copper: x}".into(),
            "operation-failed",
            "too-few-elements",
            "/c/tag",
        ),
        (
            "c: {tag: [a, b, c], copper: x}".into(),
            "operation-failed",
            "too-many-elements",
            "/c/tag",
        ),
        (
            base("uplink: q"),
            "data-missing",
            "instance-required",
            "/c/uplink",
        ),
        (
            "c: {tag: [a]}".into(),
            "data-missing",
            "missing-choice",
            "/c",
        ),
        (
            "c: {tag: [a], copper: x, fiber: y}".into(),
            "bad-element",
            "",
            "/c",
        ),
        (
            base("port: [{name: p, addr: a, speed: 1}, {name: q, addr: a, speed: 1}]"),
            "operation-failed",
            "data-not-unique",
            "/c/port[name=q]",
        ),
    ];
    for (yaml, tag, app, path) in cases {
        let (t, a, p, _) = problem(&yaml);
        assert_eq!(
            (t.as_str(), a.as_str(), p.as_str()),
            (tag, app, path),
            "{yaml}"
        );
    }
}

#[test]
fn the_message_of_the_module_and_the_info_are_kept() {
    let (.., m) = problem("c: {tag: [a], copper: x, n: 10}");
    assert!(m.contains("a small number is at most 9"), "{m}");
    let (.., m) = problem("c: {tag: [a], copper: x, own: 0}");
    assert!(m.contains("not zero"), "{m}");
    let mut db = db();
    db.write("c: {tag: [a], port: [{name: p, addr: a, speed: 1}, {name: q, addr: a, speed: 1}]}")
        .unwrap();
    let info: Vec<_> = db
        .validate()
        .into_iter()
        .flat_map(|i| i.error_info)
        .collect();
    assert!(
        info.contains(&("non-unique".into(), "/c/port[name=q]/addr".into())),
        "{info:?}"
    );
    assert!(
        info.contains(&("missing-choice".into(), "media".into())),
        "{info:?}"
    );
    // a missing key, through the validation of a tree that was built without the schema
    let mut plain = Ydb::new("p");
    plain.write("c: {port: [{addr: a}]}").unwrap();
    let set = db.schema().unwrap();
    let issues = set.validate(plain.root(), true);
    assert!(
        issues.iter().any(|i| i.error_tag == "missing-element"),
        "{issues:?}"
    );
}
