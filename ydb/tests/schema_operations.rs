//! Parameters of `rpc`, `action` and `notification` (RFC 7950 §7.14 to §7.16, §8.1): types,
//! `mandatory`, `when` and `must` with the operation as context node (§6.4.1, §7.5.3).
//! Every rule has a case that passes and one that is reported.

use ydb::{Error, Node, Path, SchemaSet, Ydb};

const MODULE: &str = r#"module o { yang-version 1.1; namespace "urn:o"; prefix o;
  leaf limit { type uint8; }
  rpc reboot {
    input {
      leaf delay { type uint8; mandatory true; }
      leaf reason { type string; }
      must 'delay <= /limit' { error-message "delay over limit"; }
    }
    output {
      leaf status { type string; mandatory true; }
      leaf code { type uint8; must '. < 100' { error-message "code too big"; } }
    }
  }
  list iface {
    key name;
    leaf name { type string; }
    leaf up { type boolean; }
    action reset {
      input {
        leaf hard { type boolean; }
        leaf why { type string; when "../hard = 'true'"; }
        must "../up = 'true'" { error-message "interface is down"; }
      }
      output { leaf done { type boolean; mandatory true; } }
    }
    notification down {
      leaf reason { type string; mandatory true; }
      must "../up = 'false'" { error-message "interface is up"; }
    }
  }
  notification alarm { leaf level { type uint8; must '. <= 5' { error-message "level too high"; } } }
  notification link-failure {
    leaf if-name { type leafref { path "/iface/name"; } }
    leaf up { type leafref { path "/iface[name = current()/../if-name]/up"; } }
  }
}"#;

const DATA: &str = "limit: 10\niface:\n  - {name: eth0, up: true}\n  - {name: eth1, up: false}\n";

fn schema(test: &str) -> SchemaSet {
    let dir = std::env::temp_dir().join(format!("ydb-ops-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("o.yang");
    std::fs::write(&f, MODULE).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap_or_else(|e| panic!("{e}"));
    s
}

fn db(test: &str) -> Ydb {
    let mut d = Ydb::new(test);
    d.set_schema(schema(test));
    d.write(DATA).unwrap();
    d
}

fn issues(r: Result<Vec<ydb::Issue>, Error>) -> Vec<String> {
    r.unwrap_or_else(|e| panic!("{e}"))
        .iter()
        .map(|i| format!("{}: {}", i.path, i.message))
        .collect()
}

fn reported(i: &[String], needle: &str) {
    assert!(
        i.iter().any(|m| m.contains(needle)),
        "expected `{needle}`, got {i:?}"
    );
}

// --- rpc ------------------------------------------------------------------------------

#[test]
fn valid_rpc_input_has_no_issues() {
    let i = issues(db("rpc-ok").validate_input(".reboot", "delay: 5\nreason: x\n"));
    assert!(i.is_empty(), "{i:?}");
}

#[test]
fn a_missing_mandatory_parameter_is_reported_at_its_path() {
    let i = issues(db("rpc-mand").validate_input(".reboot", "reason: x\n"));
    reported(&i, ".reboot.delay: mandatory leaf is missing");
}

#[test]
fn a_parameter_of_the_wrong_type_is_reported() {
    let i = issues(db("rpc-type").validate_input(".reboot", "delay: 300\n"));
    assert!(i.iter().any(|m| m.starts_with(".reboot.delay:")), "{i:?}");
}

#[test]
fn the_must_of_input_has_the_operation_as_context_and_reads_the_data() {
    // delay 20 > /limit 10
    let i = issues(db("rpc-must").validate_input(".reboot", "delay: 20\n"));
    reported(&i, "delay over limit");
    assert!(i.iter().any(|m| m.starts_with(".reboot:")), "{i:?}");
}

#[test]
fn an_unknown_parameter_is_reported_only_when_strict() {
    let s = schema("rpc-strict");
    let data = Node::from_yaml(DATA).unwrap();
    let input = Node::from_yaml("delay: 1\nbogus: 1\n").unwrap();
    let p = Path::parse(".reboot").unwrap();
    assert!(s
        .validate_input(&data, &p, &input, false)
        .unwrap()
        .is_empty());
    let i = issues(s.validate_input(&data, &p, &input, true));
    reported(&i, "not defined");
}

#[test]
fn output_requires_its_mandatory_parameters_and_checks_must() {
    let d = db("rpc-out");
    assert!(issues(d.validate_output(".reboot", "status: ok\ncode: 5\n")).is_empty());
    reported(
        &issues(d.validate_output(".reboot", "code: 5\n")),
        ".reboot.status: mandatory leaf is missing",
    );
    reported(
        &issues(d.validate_output(".reboot", "status: ok\ncode: 200\n")),
        "code too big",
    );
}

// --- action ---------------------------------------------------------------------------

#[test]
fn an_action_is_checked_in_the_context_of_its_list_entry() {
    let d = db("act");
    // eth0 is up: the `must "../up = 'true'"` holds
    let i = issues(d.validate_input(".iface[name=eth0].reset", "hard: false\n"));
    assert!(i.is_empty(), "{i:?}");
    // eth1 is down
    reported(
        &issues(d.validate_input(".iface[name=eth1].reset", "hard: false\n")),
        "interface is down",
    );
}

#[test]
fn a_when_of_an_action_parameter_sees_the_other_parameters() {
    let d = db("act-when");
    let ok = issues(d.validate_input(".iface[name=eth0].reset", "hard: true\nwhy: x\n"));
    assert!(ok.is_empty(), "{ok:?}");
    let bad = issues(d.validate_input(".iface[name=eth0].reset", "hard: false\nwhy: x\n"));
    reported(&bad, "is false");
}

#[test]
fn action_output_requires_its_mandatory_parameters() {
    let d = db("act-out");
    assert!(issues(d.validate_output(".iface[name=eth0].reset", "done: true\n")).is_empty());
    reported(
        &issues(d.validate_output(".iface[name=eth0].reset", "{}")),
        "mandatory leaf is missing",
    );
}

#[test]
fn an_action_needs_its_list_entry_in_the_data() {
    let d = db("act-missing");
    let e = d
        .validate_input(".iface[name=nope].reset", "hard: true\n")
        .unwrap_err();
    assert!(matches!(e, Error::NotFound(_)), "{e}");
}

// --- notification ---------------------------------------------------------------------

#[test]
fn a_top_level_notification_is_checked() {
    let d = db("notif");
    assert!(issues(d.validate_notification(".alarm", "level: 3\n")).is_empty());
    reported(
        &issues(d.validate_notification(".alarm", "level: 9\n")),
        "level too high",
    );
}

#[test]
fn a_notification_below_a_list_entry_has_the_entry_around_it() {
    let d = db("notif-list");
    // eth1 is down: `must "../up = 'false'"` holds
    let i = issues(d.validate_notification(".iface[name=eth1].down", "reason: link\n"));
    assert!(i.is_empty(), "{i:?}");
    // eth0 is up: the notification's own must fails, and `reason` is mandatory
    let i = issues(d.validate_notification(".iface[name=eth0].down", "{}"));
    reported(&i, "interface is up");
    reported(&i, "mandatory leaf is missing");
}

// --- what is not an operation ---------------------------------------------------------

#[test]
fn a_path_that_is_not_an_operation_is_an_error() {
    let d = db("not-op");
    for (op, input) in [(".limit", true), (".nothing", true), (".alarm", true)] {
        let r = if input {
            d.validate_input(op, "{}")
        } else {
            d.validate_output(op, "{}")
        };
        assert!(matches!(r, Err(Error::NotFound(_))), "{op}: {r:?}");
    }
    // a notification is no rpc, and an rpc is no notification
    assert!(d.validate_notification(".reboot", "{}").is_err());
    // no schema
    assert!(Ydb::new("x").validate_input(".reboot", "{}").is_err());
}

// --- leafref in parameters (RFC 7950 §9.9.2, the example of §9.9.6) ----------------------

#[test]
fn a_leafref_parameter_with_a_predicate_finds_its_value_in_the_data() {
    let d = db("lr-ok");
    let i = issues(d.validate_notification(".link-failure", "if-name: eth0\nup: true\n"));
    assert!(i.is_empty(), "{i:?}");
}

#[test]
fn a_leafref_parameter_with_a_predicate_refuses_a_value_of_another_entry() {
    let d = db("lr-bad");
    // `false` is the value of `up` of eth1, not of eth0
    let i = issues(d.validate_notification(".link-failure", "if-name: eth0\nup: false\n"));
    reported(&i, "has no target");
}
