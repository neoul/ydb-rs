//! Which mapping key a name in a path finds (RFC 7951 §4 qualified names).

use ydb::Ydb;

fn db(yaml: &str) -> Ydb {
    let mut db = Ydb::new("n");
    db.write(yaml).unwrap();
    db
}

#[test]
fn a_name_finds_its_module_qualified_form_and_the_reverse() {
    let mut a = db("if: {ietf-ip:ipv4: {mtu: 1500}}");
    assert_eq!(a.get("/if/ipv4/mtu").as_deref(), Some("1500"));
    a.set("/if/ipv4/mtu", "9000").unwrap();
    // the stored spelling stays and no second node appears
    assert_eq!(a.get("/if/ietf-ip:ipv4/mtu").as_deref(), Some("9000"));
    assert!(!a.root().to_yaml().contains("\n  ipv4:"));
    let mut b = db("if: {ipv4: {mtu: 1500}}");
    assert_eq!(b.get("/if/ietf-ip:ipv4/mtu").as_deref(), Some("1500"));
}

#[test]
fn keys_that_only_end_alike_are_different_nodes() {
    // addresses, MAC parts, protocol:port and names of two modules
    for (stored, asked) in [
        ("fd00::1", "2001::1"),
        ("fd00::1", "\"1\""),
        ("00:11", "aa:11"),
        ("udp:web", "tcp:web"),
        ("mod-a:x", "mod-b:x"),
        ("host:80", "\"80\""),
    ] {
        let mut d = db(&format!("m: {{\"{stored}\": {{v: 1}}}}"));
        let asked = asked.trim_matches('"');
        assert_eq!(
            d.get(&format!("/m/{asked}/v")),
            None,
            "{asked} finds {stored}"
        );
        d.set(&format!("/m/{asked}/v"), "9").unwrap();
        assert_eq!(
            d.get(&format!("/m/{stored}/v")).as_deref(),
            Some("1"),
            "{asked}"
        );
        assert_eq!(
            d.get(&format!("/m/{asked}/v")).as_deref(),
            Some("9"),
            "{asked}"
        );
    }
}

#[test]
fn the_key_of_a_list_entry_is_a_value_not_a_name() {
    let mut d = Ydb::new("n");
    d.define_list("/peers", &["name"], false).unwrap();
    d.set("/peers[name=ietf-ip:web]/v", "1").unwrap();
    assert_eq!(d.get("/peers[name=web]/v"), None);
    assert_eq!(d.get("/peers/web/v"), None);
    d.set("/peers[name=web]/v", "2").unwrap();
    assert_eq!(d.get("/peers[name=ietf-ip:web]/v").as_deref(), Some("1"));
}
