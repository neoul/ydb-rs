//! The error model: layers, the fields of one error, and the `rpc-error` of `Yangdb`
//! (docs/error-model-design.md, RFC 6241 §4.3).

use ydb::schema::SchemaSet;
use ydb::{Error, Layer, Store, Yangdb, Ydb};

const MODULE: &str = r#"
module ports {
  namespace "urn:ports";
  prefix p;
  container ports {
    leaf limit { type uint8; }
    list port {
      key name;
      leaf name { type string; }
      leaf mtu { type uint16; must ". <= 9000" { error-message "a <jumbo> frame at most"; } }
    }
  }
}
"#;

fn schema() -> SchemaSet {
    let dir = std::env::temp_dir().join(format!(
        "ydb-error-model-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ports.yang"), MODULE).unwrap();
    let mut set = SchemaSet::new();
    set.load_file(dir.join("ports.yang")).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    set
}

#[test]
fn each_error_has_a_layer_a_tag_and_one_text_form() {
    let mut db = Ydb::new("t");
    db.set_schema(schema());
    db.write("ports: {limit: 1}").unwrap();
    let e = db.write("ports: {limit: abc}").unwrap_err();
    assert_eq!(e.layer(), Layer::Schema);
    assert_eq!(e.error_tag(), "invalid-value");
    assert_eq!(e.error_path().as_deref(), Some(".ports.limit"));
    assert_eq!(
        e.to_string(),
        "schema invalid-value (invalid): .ports.limit: `abc` is not a valid uint8"
    );
    assert_eq!(e.code(), "invalid");
    for (e, code) in [
        (Error::Timeout, "timeout"),
        (Error::DataExists(".a".into()), "exists"),
        (Error::NotFound(".a".into()), "missing"),
        (Error::NotConnected("x".into()), "connection_lost"),
        (Error::InUse("x".into()), "in_use"),
    ] {
        assert_eq!(e.code(), code, "{e}");
    }
    for (e, layer, tag) in [
        (
            db.write("a: [").unwrap_err(),
            Layer::Transport,
            "malformed-message",
        ),
        (db.remove("..[").unwrap_err(), Layer::Data, "invalid-value"),
        (Error::Timeout, Layer::Protocol, "operation-failed"),
        (Error::InUse("x".into()), Layer::Protocol, "in-use"),
        (Error::DataMissing(".a".into()), Layer::Data, "data-missing"),
    ] {
        assert_eq!((e.layer(), e.error_tag()), (layer, tag), "{e}");
        assert!(
            e.to_string()
                .starts_with(&format!("{layer} {tag} ({}): ", e.code())),
            "{e}"
        );
    }
}

#[test]
fn a_transaction_and_a_commit_keep_the_fields_of_the_problem() {
    let mut d = Yangdb::new(schema);
    d.edit(
        "a",
        Store::Candidate,
        "/",
        "ports: {port: [{name: e0, mtu: 9001}]}",
    )
    .unwrap(); // the candidate store is checked at the commit
    let e = d.commit("a").unwrap_err();
    assert_eq!(e.error_app_tag(), Some("must-violation"), "{e}");
    assert_eq!(e.error_path().as_deref(), Some(".ports.port[name=e0].mtu"));
    let e = d
        .edit(
            "a",
            Store::Running,
            "/",
            "ports: {port: [{name: e0, mtu: 9001}]}",
        )
        .unwrap_err();
    assert_eq!(e.layer(), Layer::Schema, "{e}");
    assert_eq!(e.error_app_tag(), Some("must-violation"), "{e}");
    assert_eq!(e.error_path().as_deref(), Some(".ports.port[name=e0].mtu"));
}

#[test]
fn yangdb_shows_a_schema_error_as_an_rpc_error() {
    let mut d = Yangdb::new(schema);
    let e = d
        .edit(
            "a",
            Store::Running,
            "/",
            "ports: {port: [{name: e0, mtu: 9001}]}",
        )
        .unwrap_err();
    let r = d.rpc_error(&e);
    assert_eq!(r.error_type, "application");
    assert_eq!(
        r.to_xml(),
        "<rpc-error>\n\
         \x20 <error-type>application</error-type>\n\
         \x20 <error-tag>operation-failed</error-tag>\n\
         \x20 <error-severity>error</error-severity>\n\
         \x20 <error-app-tag>must-violation</error-app-tag>\n\
         \x20 <error-path xmlns:p=\"urn:ports\">/p:ports/p:port[p:name='e0']/p:mtu</error-path>\n\
         \x20 <error-message>a &lt;jumbo&gt; frame at most</error-message>\n\
         </rpc-error>\n"
    );
    let e = d
        .edit("a", Store::Running, "/", "ports: {nope: 1}")
        .unwrap_err();
    let x = d.rpc_error(&e).to_xml();
    assert!(x.contains("<error-tag>unknown-element</error-tag>"), "{x}");
    assert!(x.contains("<bad-element>nope</bad-element>"), "{x}");
    assert!(x.contains(">/p:ports/p:nope</error-path>"), "{x}");
}

#[test]
fn yangdb_shows_a_lock_refusal_with_the_protocol_type() {
    let mut d = Yangdb::new(schema);
    d.lock("7", Store::Running).unwrap();
    let e = d.lock("8", Store::Running).unwrap_err();
    let r = d.rpc_error(&e);
    assert_eq!(
        (r.error_type, r.error_tag.as_str()),
        ("protocol", "lock-denied")
    );
    assert_eq!(r.error_path, None);
    assert!(
        r.to_xml().contains("<session-id>7</session-id>"),
        "{}",
        r.to_xml()
    );
    let e = d
        .edit("8", Store::Running, "/", "ports: {limit: 1}")
        .unwrap_err();
    let r = d.rpc_error(&e);
    assert_eq!((r.error_type, r.error_tag.as_str()), ("protocol", "in-use"));
}
