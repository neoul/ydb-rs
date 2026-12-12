//! XML encoding of YANG data (RFC 7950 §7, §9). Each rule has a document that
//! holds and one that is rejected or differs.

use std::sync::Arc;

use ydb::{Error, SchemaSet, Ydb};

const OTHER: &str = "module other { yang-version 1.1; namespace \"urn:o\"; prefix o;
  identity color; identity red { base color; }
  import top { prefix t; }
  augment '/t:top' { leaf bar { type boolean; } } }";

const TOP: &str = "module top { yang-version 1.1; namespace \"urn:t\"; prefix t;
  import other { prefix o; }
  identity base; identity eth { base base; }
  container top {
    leaf u8 { type uint8; }
    leaf flag { type boolean; }
    leaf name { type string; }
    leaf nothing { type empty; }
    leaf id { type identityref { base base; } }
    leaf col { type identityref { base o:color; } }
    leaf inst { type instance-identifier; }
    leaf-list tags { type string; }
    list item { key \"b a\"; leaf a { type string; } leaf c { type uint8; } leaf b { type string; } }
    container inner { leaf x { type uint8; } }
  }
  leaf rootleaf { type string; }
}";

fn schema(test: &str) -> SchemaSet {
    let dir = std::env::temp_dir().join(format!("ydb-xml-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("top.yang"), TOP).unwrap();
    let f = dir.join("other.yang");
    std::fs::write(&f, OTHER).unwrap();
    let mut s = SchemaSet::new();
    s.add_search_path(&dir);
    s.load_file(dir.join("top.yang")).unwrap();
    s.load_file(&f).unwrap();
    s
}

fn db(test: &str, yaml: &str) -> Ydb {
    let mut d = Ydb::new(test);
    d.set_schema(schema(test));
    d.write(yaml).unwrap();
    d
}

fn empty(test: &str) -> Ydb {
    let mut d = Ydb::new(test);
    d.set_schema(schema(test));
    d
}

// --- encoding -----------------------------------------------------------------

#[test]
fn elements_carry_the_namespace_of_the_module_once() {
    let d = db("ns", "top: {u8: 5, inner: {x: 1}}\nrootleaf: r\n");
    assert_eq!(
        d.encode_xml("/").unwrap(),
        "<top xmlns=\"urn:t\"><u8>5</u8><inner><x>1</x></inner></top><rootleaf xmlns=\"urn:t\">r</rootleaf>"
    );
}

#[test]
fn a_child_from_another_module_declares_its_namespace() {
    let mut d = db("aug", "top: {u8: 1}\n");
    d.set("/top/other:bar", "true").unwrap();
    assert_eq!(
        d.encode_xml("/top").unwrap(),
        "<top xmlns=\"urn:t\"><u8>1</u8><bar xmlns=\"urn:o\">true</bar></top>"
    );
}

#[test]
fn text_is_escaped() {
    let d = db("esc", "top: {name: 'a<b&c>d'}\n");
    assert!(d
        .encode_xml("/top")
        .unwrap()
        .contains("<name>a&lt;b&amp;c&gt;d</name>"));
}

#[test]
fn empty_boolean_and_leaf_list_values() {
    let d = db("vals", "top: {flag: true, nothing: , tags: [x, y]}\n");
    let x = d.encode_xml("/top").unwrap();
    assert!(x.contains("<flag>true</flag>"), "{x}");
    assert!(x.contains("<nothing></nothing>"), "{x}");
    assert!(x.contains("<tags>x</tags><tags>y</tags>"), "{x}");
}

#[test]
fn list_entries_are_repeated_elements_with_the_keys_first_in_key_order() {
    let d = db("list", "top:\n  item:\n    - {a: A, b: B, c: 3}\n");
    // `key "b a"`: b before a, then the rest.
    assert!(d
        .encode_xml("/top")
        .unwrap()
        .contains("<item><b>B</b><a>A</a><c>3</c></item>"));
}

#[test]
fn an_identityref_is_prefixed_only_for_another_module() {
    let d = db("ident", "top: {id: eth, col: other:red}\n");
    let x = d.encode_xml("/top").unwrap();
    assert!(x.contains("<id>eth</id>"), "{x}");
    assert!(x.contains("<col xmlns:o=\"urn:o\">o:red</col>"), "{x}");
}

#[test]
fn an_instance_identifier_declares_its_prefixes() {
    let d = db(
        "inst",
        "top: {inst: '/top:top/top:item[top:b=\"x\"][top:a=\"y\"]'}\nrootleaf: r\n",
    );
    let x = d.encode_xml("/top").unwrap();
    assert!(x.contains("xmlns:top=\"urn:t\""), "{x}");
}

#[test]
fn a_missing_node_and_no_schema_are_errors() {
    let d = db("missing", "top: {u8: 1}\n");
    assert!(d.encode_xml("/top/inner").is_err());
    assert!(Ydb::new("noschema").encode_xml("/").is_err());
}

// --- decoding ------------------------------------------------------------------

#[test]
fn what_was_encoded_decodes_to_the_same_data() {
    let src = db(
        "roundtrip",
        "top:\n  u8: 5\n  flag: true\n  nothing: \n  id: eth\n  col: other:red\n  tags: [x, y]\n  item:\n    - {a: A, b: B, c: 3}\n    - {a: A2, b: B2}\nrootleaf: r\n",
    );
    let xml = src.encode_xml("/").unwrap();
    let mut dst = empty("roundtrip2");
    dst.decode_xml("/", &xml).unwrap();
    assert_eq!(dst.encode_xml("/").unwrap(), xml);
    assert_eq!(dst.get("/top/col").as_deref(), Some("other:red"));
    assert_eq!(dst.get("/top/item[b=B][a=A]/c").as_deref(), Some("3"));
    assert!(dst.validate().is_empty());
}

#[test]
fn prefixes_and_whitespace_are_read_as_xml_says() {
    let mut d = empty("prefixes");
    d.decode_xml(
        "/",
        "<?xml version=\"1.0\"?>\n<!-- c -->\n<t:top xmlns:t=\"urn:t\" xmlns:x=\"urn:o\">\n  <t:u8>5</t:u8>\n  <t:col>x:red</t:col>\n  <t:name><![CDATA[a<b]]></t:name>\n  <t:nothing/>\n</t:top>",
    )
    .unwrap();
    assert_eq!(d.get("/top/u8").as_deref(), Some("5"));
    assert_eq!(d.get("/top/col").as_deref(), Some("other:red"));
    assert_eq!(d.get("/top/name").as_deref(), Some("a<b"));
}

#[test]
fn an_unprefixed_identityref_is_in_the_default_namespace() {
    let mut d = empty("defns");
    d.decode_xml("/", "<top xmlns=\"urn:t\"><id>eth</id></top>")
        .unwrap();
    assert_eq!(d.get("/top/id").as_deref(), Some("eth"));
}

#[test]
fn a_node_can_be_decoded_at_its_path() {
    let mut d = empty("atpath");
    d.decode_xml("/top/inner", "<inner xmlns=\"urn:t\"><x>9</x></inner>")
        .unwrap();
    assert_eq!(d.get("/top/inner/x").as_deref(), Some("9"));
    assert!(
        d.decode_xml("/top/inner", "<other xmlns=\"urn:t\"/>")
            .is_err(),
        "wrong name"
    );
    assert!(
        d.decode_xml("/top/inner", "<inner xmlns=\"urn:o\"/>")
            .is_err(),
        "wrong namespace"
    );
}

#[test]
fn malformed_or_unsupported_xml_is_rejected_and_nothing_is_written() {
    let mut d = empty("bad");
    for (xml, why) in [
        ("<top xmlns=\"urn:t\"><u8>5</top>", "mismatched tag"),
        ("<top xmlns=\"urn:t\">", "not closed"),
        ("<top xmlns=\"urn:t\"><nope/></top>", "unknown element"),
        ("<top xmlns=\"urn:x\"/>", "unknown namespace"),
        (
            "<top xmlns=\"urn:t\" operation=\"merge\"/>",
            "attribute not supported",
        ),
        (
            "<top xmlns=\"urn:t\"><u8>5&bogus;</u8></top>",
            "unknown entity",
        ),
        (
            "<top xmlns=\"urn:t\"><u8>1</u8><u8>2</u8></top>",
            "a leaf twice",
        ),
        (
            "<top xmlns=\"urn:t\">text<u8>1</u8></top>",
            "text in a container",
        ),
        ("<top xmlns=\"urn:t\"><u8>x</u8></top>", "value not a uint8"),
        ("text", "text outside an element"),
    ] {
        let e = d.decode_xml("/", xml).unwrap_err();
        assert!(
            matches!(e, Error::Validation(_) | Error::Constraint(_)),
            "{why}: {e}"
        );
    }
    assert!(d.node("/top").is_none());
}

// --- through a mount -------------------------------------------------------------

#[test]
fn a_mounted_schema_is_used_for_its_subtree() {
    let dir = std::env::temp_dir().join(format!("ydb-xml-{}-mountroot", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("dev.yang"),
        "module dev { yang-version 1.1; namespace \"urn:d\"; prefix d; container devices { list device { key name; leaf name { type string; } } } }",
    )
    .unwrap();
    let make = |t: &str| {
        let mut d = Ydb::new(t);
        let mut root = SchemaSet::new();
        root.load_file(dir.join("dev.yang")).unwrap();
        d.set_schema(root);
        d.attach("/devices/device[name=*]/config", Arc::new(schema(t)))
            .unwrap();
        d
    };
    let mut a = make("mx1");
    a.write("devices:\n  device:\n    - name: r1\n      config:\n        top: {u8: 5}\n")
        .unwrap();
    let xml = a.encode_xml("/").unwrap();
    assert_eq!(
        xml,
        "<devices xmlns=\"urn:d\"><device><name>r1</name><config><top xmlns=\"urn:t\"><u8>5</u8></top></config></device></devices>"
    );
    let mut b = make("mx2");
    b.decode_xml("/", &xml).unwrap();
    assert_eq!(
        b.get("/devices/device[name=r1]/config/top/u8").as_deref(),
        Some("5")
    );
    assert!(b
        .decode_xml("/", &xml.replace("<u8>5</u8>", "<u8>zz</u8>"))
        .is_err());
}
