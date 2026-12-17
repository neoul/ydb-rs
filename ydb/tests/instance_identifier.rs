//! The built-in type `instance-identifier` (RFC 7950 §9.13): the form of a value
//! (§9.13, §14) and `require-instance` (§9.9.3). As in RFC 7951 §6.11, a prefix in
//! a value is a module name.

use ydb::Ydb;

const MODULE: &str = r#"module tm {
  yang-version 1.1;
  namespace "urn:tm";
  prefix p;
  container c { leaf x { type string; } }
  list l { key k; leaf k { type string; } leaf v { type string; } }
  leaf-list ll { type string; }
  leaf r { type instance-identifier; }
  leaf loose { type instance-identifier { require-instance false; } }
}
"#;

fn db(test: &str) -> Ydb {
    let dir = std::env::temp_dir().join(format!("ydb-iid-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("tm.yang");
    std::fs::write(&f, MODULE).unwrap();
    let mut d = Ydb::new("t");
    d.load_yang(&f).unwrap();
    d
}

/// `v` as a YAML single-quoted string.
fn quoted(v: &str) -> String {
    format!("'{}'", v.replace('\'', "''"))
}

const DATA: &str = "c: {x: a}\nl:\n  - {k: one, v: b}\nll: [p1, p2]\n";

#[test]
fn a_value_of_the_form_of_section_14_is_accepted() {
    for v in [
        "/tm:c",
        "/tm:c/tm:x",
        "/tm:c/x",
        "/tm:l[tm:k='one']",
        "/tm:l[k=\"one\"]/tm:v",
        "/tm:l[ k = 'one' ]",
        "/tm:ll[.='p1']",
        "/tm:l[1]",
    ] {
        let mut d = db("form-ok");
        assert!(d.write(&format!("r: {}\n", quoted(v))).is_ok(), "{v}");
    }
}

#[test]
fn a_value_that_is_not_of_that_form_is_refused() {
    for v in [
        "tm:c",
        "",
        "/",
        "//tm:c",
        "/tm:c/",
        "/tm:c[",
        "/tm:l[k=one]",
        "/tm:l[k='one'",
        "/tm:l[0]",
        "/1c",
        "/tm:c/tm:x/../tm:x",
        "/tm:l[k='one' or k='two']",
    ] {
        let mut d = db("form-bad");
        assert!(d.write(&format!("r: {}\n", quoted(v))).is_err(), "{v}");
    }
}

#[test]
fn a_value_whose_node_exists_is_valid() {
    for v in [
        "/tm:c/tm:x",
        "/tm:l[tm:k='one']/tm:v",
        "/tm:ll[.='p2']",
        "/tm:c",
    ] {
        let mut d = db("exists");
        d.write(DATA).unwrap();
        d.write(&format!("r: {}\n", quoted(v))).unwrap();
        let issues = d.validate();
        assert!(issues.is_empty(), "{v}: {issues:?}");
    }
}

#[test]
fn a_value_whose_node_does_not_exist_is_an_issue() {
    for v in [
        "/tm:c/tm:nothere",
        "/tm:l[tm:k='two']/tm:v",
        "/tm:ll[.='p3']",
    ] {
        let mut d = db("missing");
        d.write(DATA).unwrap();
        d.write(&format!("r: {}\n", quoted(v))).unwrap();
        let issues = d.validate();
        assert_eq!(issues.len(), 1, "{v}: {issues:?}");
        assert_eq!(issues[0].error_tag, "data-missing", "{v}");
        assert_eq!(
            issues[0].error_app_tag.as_deref(),
            Some("instance-required")
        );
        assert!(issues[0].message.contains(v), "{}", issues[0].message);
    }
}

#[test]
fn require_instance_false_accepts_a_value_whose_node_does_not_exist() {
    let mut d = db("loose");
    d.write("loose: /tm:c/tm:nothere\n").unwrap();
    assert!(d.validate().is_empty());
}

#[test]
fn a_value_with_a_prefix_that_is_not_a_module_name_is_an_issue() {
    let mut d = db("prefix");
    d.write(DATA).unwrap();
    d.write("r: /p:c/p:x\n").unwrap();
    let issues = d.validate();
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error_tag, "invalid-value");
    assert!(
        issues[0].message.contains("/p:c/p:x"),
        "{}",
        issues[0].message
    );
}

#[test]
fn an_unprefixed_step_is_in_the_module_of_its_parent() {
    // RFC 7951 §6.11: a member name is qualified only where its module
    // differs from the module of the parent, so `grandchild` below is in
    // module `b`, the module of `child`, not in module `a` of the first step.
    let dir = std::env::temp_dir().join(format!("ydb-iid-{}-parent", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("a.yang"),
        "module a { yang-version 1.1; namespace \"urn:a\"; prefix a;\n\
         container root { leaf r { type instance-identifier; } } }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("b.yang"),
        "module b { yang-version 1.1; namespace \"urn:b\"; prefix b;\n\
         import a { prefix a; }\n\
         augment /a:root { container child { leaf grandchild { type string; } } } }\n",
    )
    .unwrap();
    let mut d = Ydb::new("t");
    d.load_yang(dir.join("b.yang")).unwrap();
    d.write("root:\n  r: /a:root/b:child/grandchild\n  \"b:child\": {grandchild: x}\n")
        .unwrap();
    let issues = d.validate();
    assert!(issues.is_empty(), "{issues:?}");
    // The same name in the module of the first step does not exist.
    d.write("root:\n  r: /a:root/b:child/a:grandchild\n")
        .unwrap();
    assert_eq!(d.validate().len(), 1, "{:?}", d.validate());
}
