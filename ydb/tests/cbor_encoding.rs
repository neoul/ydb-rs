//! CBOR encoding of YANG data (RFC 9254, names as keys). Each rule has data that
//! encodes as the RFC says and data that is rejected.

use ydb::{Cbor, Error, SchemaSet, Ydb};

const OTHER: &str = "module other { yang-version 1.1; namespace \"urn:o\"; prefix o;
  identity color; identity red { base color; }
  import top { prefix t; }
  augment '/t:top' { leaf bar { type boolean; } } }";

const TOP: &str = "module top { yang-version 1.1; namespace \"urn:t\"; prefix t;
  import other { prefix o; }
  container top {
    leaf u8 { type uint8; }
    leaf i16 { type int16; }
    leaf u64 { type uint64; }
    leaf i64 { type int64; }
    leaf dec { type decimal64 { fraction-digits 2; } }
    leaf flag { type boolean; }
    leaf name { type string; }
    leaf nothing { type empty; }
    leaf key { type binary; }
    leaf status { type enumeration { enum up { value 1; } enum down { value 2; } enum testing { value 3; } } }
    leaf alarm { type bits { bit unknown; bit under-repair; bit critical; bit major; bit minor; bit warning { position 8; } bit indeterminate { position 128; } } }
    leaf col { type identityref { base o:color; } }
    leaf either { type union { type uint8; type enumeration { enum unbounded; } } }
    leaf flags2 { type union { type bits { bit a; bit b; } type uint8; } }
    leaf-list tags { type string; }
    list item { key name; leaf name { type string; } leaf size { type uint8; } }
    container inner { leaf x { type uint8; } }
  }
}";

fn schema(test: &str) -> SchemaSet {
    let dir = std::env::temp_dir().join(format!("ydb-cbor-{}-{test}", std::process::id()));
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

/// The CBOR item of `top:top`'s member `name`.
fn member(d: &Ydb, name: &str) -> Cbor {
    let c = Cbor::from_bytes(&d.encode_cbor("/").unwrap()).unwrap();
    let Cbor::Map(m) = c else { panic!("map") };
    let (_, Cbor::Map(top)) = &m[0] else {
        panic!("top")
    };
    top.iter()
        .find(|(k, _)| *k == Cbor::Text(name.into()))
        .unwrap_or_else(|| panic!("no member {name}"))
        .1
        .clone()
}

fn t(s: &str) -> Cbor {
    Cbor::Text(s.into())
}

// --- the CBOR item reader and writer ---------------------------------------------------

#[test]
fn cbor_items_round_trip_and_use_the_shortest_integer_form() {
    for (c, hex) in [
        (Cbor::Int(0), "00"),
        (Cbor::Int(23), "17"),
        (Cbor::Int(24), "1818"),
        (Cbor::Int(1280), "190500"),
        (Cbor::Int(-300), "39012b"),
        (Cbor::Int(u64::MAX as i128), "1bffffffffffffffff"),
        (t("eth0"), "6465746830"),
        (Cbor::Bool(true), "f5"),
        (Cbor::Null, "f6"),
        (Cbor::Bytes(vec![1, 2]), "420102"),
    ] {
        let b = c.to_bytes();
        assert_eq!(hex_of(&b), hex);
        assert_eq!(Cbor::from_bytes(&b).unwrap(), c);
    }
}

fn hex_of(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[test]
fn indefinite_lengths_are_read() {
    // [_ 1, 2], {_ "a": 1}, (_ "ab" "c")
    assert_eq!(
        Cbor::from_bytes(&[0x9f, 1, 2, 0xff]).unwrap(),
        Cbor::Array(vec![Cbor::Int(1), Cbor::Int(2)])
    );
    assert_eq!(
        Cbor::from_bytes(&[0xbf, 0x61, b'a', 1, 0xff]).unwrap(),
        Cbor::Map(vec![(t("a"), Cbor::Int(1))])
    );
    assert_eq!(
        Cbor::from_bytes(&[0x7f, 0x62, b'a', b'b', 0x61, b'c', 0xff]).unwrap(),
        t("abc")
    );
}

#[test]
fn broken_cbor_is_rejected() {
    for (b, why) in [
        (vec![0x18], "missing argument byte"),
        (vec![0x62, b'a'], "text shorter than its length"),
        (vec![0x01, 0x02], "bytes after the item"),
        (vec![0x9f, 1], "indefinite array not closed"),
        (vec![0x62, 0xff, 0xff], "text is not UTF-8"),
        (vec![0x1c], "reserved additional information"),
        (vec![], "empty"),
    ] {
        assert!(Cbor::from_bytes(&b).is_err(), "{why}");
    }
}

// --- structure (§3.3, §4) -------------------------------------------------------------

#[test]
fn a_container_is_a_map_with_qualified_top_level_names() {
    let d = db("map", "top: {u8: 54, inner: {x: 1}}\n");
    let c = Cbor::from_bytes(&d.encode_cbor("/").unwrap()).unwrap();
    assert_eq!(
        c,
        Cbor::Map(vec![(
            t("top:top"),
            Cbor::Map(vec![
                (t("u8"), Cbor::Int(54)),
                (t("inner"), Cbor::Map(vec![(t("x"), Cbor::Int(1))])),
            ])
        )])
    );
}

#[test]
fn a_node_from_another_module_is_qualified() {
    let mut d = db("aug", "top: {u8: 1}\n");
    d.set("/top/other:bar", "true").unwrap();
    assert_eq!(member(&d, "other:bar"), Cbor::Bool(true));
}

#[test]
fn a_list_is_an_array_of_maps_and_a_leaf_list_an_array() {
    let d = db(
        "lists",
        "top:\n  item:\n    - {name: a, size: 1}\n  tags: [x, y]\n",
    );
    assert_eq!(
        member(&d, "item"),
        Cbor::Array(vec![Cbor::Map(vec![
            (t("name"), t("a")),
            (t("size"), Cbor::Int(1))
        ])])
    );
    assert_eq!(member(&d, "tags"), Cbor::Array(vec![t("x"), t("y")]));
}

// --- types (§6) -------------------------------------------------------------------------

#[test]
fn integers_are_cbor_integers_including_64_bit() {
    let d = db(
        "ints",
        "top: {u8: 5, i16: -300, u64: 18446744073709551615, i64: -9}\n",
    );
    assert_eq!(member(&d, "i16"), Cbor::Int(-300));
    assert_eq!(member(&d, "u64"), Cbor::Int(u64::MAX as i128));
    assert_eq!(member(&d, "i64"), Cbor::Int(-9));
}

#[test]
fn decimal64_is_a_decimal_fraction() {
    let d = db("dec", "top: {dec: 2.57}\n");
    // RFC 9254 §6.3: 4([-2, 257])
    assert_eq!(
        member(&d, "dec"),
        Cbor::Tag(
            4,
            Box::new(Cbor::Array(vec![Cbor::Int(-2), Cbor::Int(257)]))
        )
    );
    let d = db("dec2", "top: {dec: -0.05}\n");
    assert_eq!(
        member(&d, "dec"),
        Cbor::Tag(4, Box::new(Cbor::Array(vec![Cbor::Int(-2), Cbor::Int(-5)])))
    );
}

#[test]
fn empty_boolean_and_binary_have_their_cbor_types() {
    let d = db(
        "misc",
        "top: {flag: false, nothing: , key: Hxzmo/QmYNiI2SpNgDBHbg==}\n",
    );
    assert_eq!(member(&d, "flag"), Cbor::Bool(false));
    assert_eq!(member(&d, "nothing"), Cbor::Null);
    assert_eq!(
        member(&d, "key"),
        Cbor::Bytes(vec![
            0x1f, 0x1c, 0xe6, 0xa3, 0xf4, 0x26, 0x60, 0xd8, 0x88, 0xd9, 0x2a, 0x4d, 0x80, 0x30,
            0x47, 0x6e
        ])
    );
}

#[test]
fn an_enumeration_is_its_integer_value() {
    let d = db("enum", "top: {status: testing}\n");
    assert_eq!(member(&d, "status"), Cbor::Int(3)); // RFC 9254 §6.6 example
}

#[test]
fn bits_use_the_byte_string_forms_of_the_rfc() {
    // §6.7: critical(2), warning(8), indeterminate(128) = [h'0401', 14, h'01']
    let d = db("bits", "top: {alarm: critical warning indeterminate}\n");
    assert_eq!(
        member(&d, "alarm"),
        Cbor::Array(vec![
            Cbor::Bytes(vec![4, 1]),
            Cbor::Int(14),
            Cbor::Bytes(vec![1])
        ])
    );
    // under-repair and critical: a single byte string, no array
    let d = db("bits2", "top: {alarm: under-repair critical}\n");
    assert_eq!(member(&d, "alarm"), Cbor::Bytes(vec![0x06]));
}

#[test]
fn an_identityref_is_its_qualified_name_text() {
    let d = db("ident", "top: {col: other:red}\n");
    assert_eq!(member(&d, "col"), t("other:red"));
}

#[test]
fn enumeration_and_bits_in_a_union_are_tagged_text() {
    let d = db("union", "top: {either: unbounded}\n");
    assert_eq!(
        member(&d, "either"),
        Cbor::Tag(44, Box::new(t("unbounded")))
    );
    let d = db("union2", "top: {either: 7}\n");
    assert_eq!(member(&d, "either"), Cbor::Int(7));
    let d = db("union3", "top: {flags2: a b}\n");
    assert_eq!(member(&d, "flags2"), Cbor::Tag(43, Box::new(t("a b"))));
}

// --- decoding -----------------------------------------------------------------------------

#[test]
fn what_was_encoded_decodes_to_the_same_data() {
    let src = db(
        "roundtrip",
        "top:\n  u8: 5\n  i16: -300\n  u64: 18446744073709551615\n  dec: -12.50\n  flag: true\n  nothing: \n  key: Hxzmo/QmYNiI2SpNgDBHbg==\n  status: down\n  alarm: critical warning indeterminate\n  col: other:red\n  either: unbounded\n  flags2: a b\n  tags: [x, y]\n  item:\n    - {name: a, size: 1}\n",
    );
    let bytes = src.encode_cbor("/").unwrap();
    let mut dst = empty("roundtrip2");
    dst.decode_cbor("/", &bytes).unwrap();
    assert_eq!(dst.encode_cbor("/").unwrap(), bytes);
    assert_eq!(dst.encode_json("/").unwrap(), src.encode_json("/").unwrap());
    assert_eq!(dst.get("/top/status").as_deref(), Some("down"));
    assert!(dst.validate().is_empty());
}

#[test]
fn indefinite_length_maps_and_arrays_are_accepted_when_decoding() {
    let mut d = empty("indef");
    // {_ "top:top": {_ "tags": [_ "x"]}}
    let mut b = vec![0xbf];
    b.extend(t("top:top").to_bytes());
    b.push(0xbf);
    b.extend(t("tags").to_bytes());
    b.extend([0x9f]);
    b.extend(t("x").to_bytes());
    b.extend([0xff, 0xff, 0xff]);
    d.decode_cbor("/", &b).unwrap();
    assert_eq!(d.get("/top/tags[0]").as_deref(), Some("x"));
}

#[test]
fn a_node_can_be_decoded_at_its_path() {
    let src = db("atpath", "top: {inner: {x: 9}}\n");
    let bytes = src.encode_cbor("/top/inner").unwrap();
    let mut d = empty("atpath2");
    d.decode_cbor("/top/inner", &bytes).unwrap();
    assert_eq!(d.get("/top/inner/x").as_deref(), Some("9"));
}

fn enc_top(members: Vec<(Cbor, Cbor)>) -> Vec<u8> {
    Cbor::Map(vec![(t("top:top"), Cbor::Map(members))]).to_bytes()
}

#[test]
fn a_cbor_type_that_does_not_fit_the_yang_type_is_rejected() {
    let mut d = empty("wrong");
    for (m, why) in [
        (vec![(t("u8"), t("5"))], "text for uint8"),
        (vec![(t("u64"), t("5"))], "text for uint64"),
        (vec![(t("flag"), t("true"))], "text for boolean"),
        (vec![(t("nothing"), Cbor::Bool(true))], "true for empty"),
        (vec![(t("name"), Cbor::Int(5))], "integer for string"),
        (vec![(t("key"), t("abc="))], "text for binary"),
        (
            vec![(t("status"), t("up"))],
            "text for enumeration outside a union",
        ),
        (vec![(t("status"), Cbor::Int(9))], "enum value not defined"),
        (
            vec![(t("alarm"), Cbor::Array(vec![Cbor::Int(1)]))],
            "bits array ending in an integer",
        ),
        (
            vec![(
                t("alarm"),
                Cbor::Array(vec![Cbor::Bytes(vec![1]), Cbor::Bytes(vec![1])]),
            )],
            "adjacent byte strings",
        ),
        (
            vec![(t("alarm"), Cbor::Bytes(vec![0x80]))],
            "undefined bit position 7",
        ),
        (vec![(t("tags"), t("x"))], "text for leaf-list"),
        (vec![(t("item"), Cbor::Map(vec![]))], "map for list"),
        (
            vec![(t("u8"), Cbor::Int(300))],
            "out of range after decoding",
        ),
        (vec![(t("nope"), Cbor::Int(1))], "unknown member"),
    ] {
        let e = d.decode_cbor("/", &enc_top(m)).unwrap_err();
        assert!(
            matches!(e, Error::Validation(_) | Error::Constraint(_)),
            "{why}: {e}"
        );
    }
    assert!(d.node("/top").is_none(), "nothing was written");
}

#[test]
fn sids_are_rejected_with_a_reason() {
    let mut d = empty("sid");
    let by_sid = Cbor::Map(vec![(Cbor::Int(1720), Cbor::Map(vec![]))]).to_bytes();
    let e = d.decode_cbor("/", &by_sid).unwrap_err();
    assert!(e.to_string().contains("SID"), "{e}");
    let tagged = Cbor::Map(vec![(Cbor::Tag(47, Box::new(Cbor::Int(1))), Cbor::Null)]).to_bytes();
    assert!(d.decode_cbor("/", &tagged).is_err());
    let idref = enc_top(vec![(t("col"), Cbor::Int(1880))]);
    assert!(d
        .decode_cbor("/", &idref)
        .unwrap_err()
        .to_string()
        .contains("SID"));
}

#[test]
fn a_duplicate_key_and_a_non_map_are_rejected() {
    let mut d = empty("dup");
    assert!(d
        .decode_cbor(
            "/",
            &enc_top(vec![(t("u8"), Cbor::Int(1)), (t("u8"), Cbor::Int(2))])
        )
        .is_err());
    assert!(d.decode_cbor("/", &Cbor::Array(vec![]).to_bytes()).is_err());
    assert!(d.decode_cbor("/", &[0xff]).is_err());
    assert!(Ydb::new("noschema").encode_cbor("/").is_err());
}
