//! The subset of a schema: the part that a subscription pattern can match, as YAML, and the
//! schema that a peer builds from it (docs/peer-schema-design.md).

use ydb::path::Path;
use ydb::{Error, Node, SchemaSet};

const BODY: &str = r#"
  identity animal;
  identity cat { base animal; }
  identity plant;
  typedef percent { type uint8 { range "0..100"; } }
  typedef half { type percent { range "0..50" { error-app-tag too-much; error-message "half only"; } } }
  container ifs {
    list if {
      key name;
      leaf name { type string { length "1..8"; } }
      leaf mtu { type uint16 { range "68..9000"; } }
      leaf mode { type enumeration { enum access; enum trunk; } }
      leaf load { type half; }
      leaf label { type string { pattern "[a-z]+"; pattern "bad.*" { modifier invert-match; error-app-tag no-bad; } } }
      leaf flags { type bits { bit up; bit lower; } }
      leaf ratio { type decimal64 { fraction-digits 2; range "0.5..9.75"; } }
      leaf either { type union { type uint8; type enumeration { enum auto; } } }
      leaf kind { type identityref { base animal; } }
      leaf peer { type leafref { path "../../if/mtu"; } }
      leaf on { type boolean; }
      leaf mark { type empty; }
      leaf-list tag { type string { length "2"; } ordered-by user; }
      choice how {
        case a { leaf fixed { type uint8; } }
        case b { leaf auto { type boolean; } }
      }
      list addr {
        key "ip port";
        leaf ip { type string { pattern "[0-9.]+"; } }
        leaf port { type uint16; }
        leaf note { type string; }
      }
    }
  }
  container sys {
    presence "it is there";
    leaf host { type string; }
    leaf up { config false; type uint32; }
  }
"#;

fn schema(test: &str) -> SchemaSet {
    let dir = std::env::temp_dir().join(format!("ydb-subset-{}-{test}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let f = dir.join("m.yang");
    let m = format!("module m {{ yang-version 1.1; namespace \"urn:m\"; prefix m;\n{BODY}\n}}");
    std::fs::write(&f, m).unwrap();
    let mut s = SchemaSet::new();
    s.load_file(&f).unwrap_or_else(|e| panic!("{e}"));
    s
}

/// What a schema says of a write: the tag, the path, the app-tag and the message of the
/// refusal.
type Refusal = (String, String, Option<String>, String);

fn check(s: &SchemaSet, path: &str, yaml: &str) -> Result<(), Refusal> {
    let at = Path::parse(path).unwrap();
    let mut node = Node::from_yaml(yaml).unwrap();
    s.check_path(&at)
        .and_then(|()| s.annotate(&mut node, &at, true))
        .map_err(|e| match e {
            Error::Constraint(i) => (
                i.error_tag.to_owned(),
                i.path.to_slash(),
                i.error_app_tag.clone(),
                i.message.clone(),
            ),
            other => panic!("{other}"),
        })
}

/// The names of the nodes of a subset, with the names of their children in `(...)`.
fn names(nodes: &Node) -> String {
    let one = |n: &Node| {
        let name = n.get("name").and_then(Node::as_str).unwrap().to_owned();
        match n.get("children") {
            Some(c) => format!("{name}({})", names(c)),
            None => name,
        }
    };
    let list: Vec<String> = nodes.children().map(|(_, n)| one(n)).collect();
    list.join(" ")
}

fn subset_names(s: &SchemaSet, pattern: &str) -> String {
    let subset = s.subset(pattern).unwrap();
    subset.get("nodes").map(names).unwrap_or_default()
}

const ENTRY: &str = "name mtu mode load label flags ratio either kind peer on mark tag \
                     how(a(fixed) b(auto)) addr(ip port note)";

#[test]
fn a_schema_from_a_subset_refuses_the_same_values_as_the_schema() {
    let hub = schema("same");
    let peer = SchemaSet::from_subset(&hub.subset("/**").unwrap()).unwrap();
    let right = [
        ("/ifs/if[name=e0]/mtu", "1500"),
        ("/ifs/if[name=e0]/mode", "trunk"),
        ("/ifs/if[name=e0]/load", "50"),
        ("/ifs/if[name=e0]/label", "abc"),
        ("/ifs/if[name=e0]/flags", "up lower"),
        ("/ifs/if[name=e0]/ratio", "9.75"),
        ("/ifs/if[name=e0]/either", "auto"),
        ("/ifs/if[name=e0]/either", "7"),
        ("/ifs/if[name=e0]/kind", "cat"),
        ("/ifs/if[name=e0]/kind", "m:cat"),
        ("/ifs/if[name=e0]/peer", "9000"),
        ("/ifs/if[name=e0]/on", "true"),
        ("/ifs/if[name=e0]/tag", "[ab, cd]"),
        ("/ifs/if[name=e0]/fixed", "1"),
        ("/ifs/if[name=e0]/addr[ip=1.2.3.4][port=80]/note", "x"),
        (
            "/ifs/if[name=e0]",
            "{mtu: 68, addr: [{ip: 1.1.1.1, port: 1}]}",
        ),
        ("/ifs", "{if: [{name: e1, mtu: 100}]}"),
        ("/sys/host", "a"),
        ("/sys", "{host: a, up: 3}"),
    ];
    for (path, yaml) in right {
        assert_eq!(check(&hub, path, yaml), Ok(()), "{path} {yaml}");
        assert_eq!(check(&peer, path, yaml), Ok(()), "{path} {yaml}");
    }
    let wrong = [
        ("/ifs/if[name=e0]/mtu", "67"),
        ("/ifs/if[name=e0]/mtu", "many"),
        ("/ifs/if[name=e0]/mode", "hybrid"),
        ("/ifs/if[name=e0]/load", "51"),
        ("/ifs/if[name=e0]/load", "101"),
        ("/ifs/if[name=e0]/label", "ABC"),
        ("/ifs/if[name=e0]/label", "badly"),
        ("/ifs/if[name=e0]/flags", "up side"),
        ("/ifs/if[name=e0]/ratio", "9.755"),
        ("/ifs/if[name=e0]/ratio", "0.25"),
        ("/ifs/if[name=e0]/either", "manual"),
        ("/ifs/if[name=e0]/peer", "9001"),
        ("/ifs/if[name=e0]/on", "yes"),
        ("/ifs/if[name=e0]/tag", "[ab, cde]"),
        ("/ifs/if[name=e0]/fixed", "256"),
        ("/ifs/if[name=e0]/none", "1"),
        ("/ifs/if[name=e0]/mtu", "{a: 1}"),
        ("/ifs/if[name=e0]", "{mtu: 68, none: 1}"),
        ("/ifs/if[name=much-too-long]/mtu", "68"),
        ("/ifs/if[name=e0]/addr[ip=x][port=80]/note", "x"),
        ("/ifs/if[name=e0]/addr[ip=1.1.1.1][port=port]/note", "x"),
        ("/ifs", "{if: [{name: e1, mtu: 1}]}"),
        ("/ifs", "{if: 3}"),
        ("/none", "1"),
        ("/sys/host/deep", "1"),
    ];
    for (path, yaml) in wrong {
        let of_hub = check(&hub, path, yaml);
        assert!(of_hub.is_err(), "{path} {yaml}");
        assert_eq!(check(&peer, path, yaml), of_hub, "{path} {yaml}");
    }
    // An identity: the peer has the allowed names only, so its message is another one.
    for value in ["dog", "plant", "m:plant", "x:cat"] {
        let path = "/ifs/if[name=e0]/kind";
        let (tag, at, app_tag, _) = check(&hub, path, value).unwrap_err();
        let of_peer = check(&peer, path, value).unwrap_err();
        assert_eq!((&tag, &at, &app_tag), (&of_peer.0, &of_peer.1, &of_peer.2));
        assert_eq!(tag, "invalid-value");
        assert!(of_peer.3.contains(value), "{}", of_peer.3);
    }
}

#[test]
fn a_restriction_keeps_its_error_texts_in_a_subset() {
    let hub = schema("texts");
    let peer = SchemaSet::from_subset(&hub.subset("/ifs/if/*/load").unwrap()).unwrap();
    let (tag, path, app_tag, message) = check(&peer, "/ifs/if[name=e0]/load", "51").unwrap_err();
    assert_eq!(tag, "invalid-value");
    assert_eq!(path, "/ifs/if[name=e0]/load");
    assert_eq!(app_tag.as_deref(), Some("too-much"));
    assert_eq!(message, "half only");
    let peer = SchemaSet::from_subset(&hub.subset("/ifs/if/*/label").unwrap()).unwrap();
    let refused = check(&peer, "/ifs/if[name=e0]/label", "badly").unwrap_err();
    assert_eq!(refused.2.as_deref(), Some("no-bad"));
}

#[test]
fn the_subset_of_a_pattern_has_the_nodes_that_the_pattern_can_match() {
    let s = schema("patterns");
    let all = format!("ifs(if({ENTRY})) sys(host up)");
    assert_eq!(subset_names(&s, "/**"), all);
    assert_eq!(subset_names(&s, "/*"), all);
    assert_eq!(subset_names(&s, "/"), all);
    assert_eq!(subset_names(&s, "/ifs"), format!("ifs(if({ENTRY}))"));
    assert_eq!(subset_names(&s, "/ifs/**"), format!("ifs(if({ENTRY}))"));
    assert_eq!(subset_names(&s, "/m:ifs/if"), format!("ifs(if({ENTRY}))"));
    // The hub compares a pattern with the data by the names without the modules, because a path of the
    // data has no module names. So the subset has the node too.
    assert_eq!(subset_names(&s, "/x:ifs/if"), format!("ifs(if({ENTRY}))"));
    assert_eq!(subset_names(&s, "/sys/x:host"), "sys(host)");
    assert_eq!(subset_names(&s, "/ifs/if/*"), format!("ifs(if({ENTRY}))"));
    assert_eq!(
        subset_names(&s, "/ifs/if[name=e0]"),
        format!("ifs(if({ENTRY}))")
    );
    // a list on the way keeps its key leaves
    assert_eq!(subset_names(&s, "/ifs/if/*/mtu"), "ifs(if(name mtu))");
    assert_eq!(
        subset_names(&s, "/ifs/if[name=e0]/mtu"),
        "ifs(if(name mtu))"
    );
    assert_eq!(subset_names(&s, "/ifs/*/*/mode"), "ifs(if(name mode))");
    // `mtu` can be the key of an entry too, so `**` before it gives the list
    assert_eq!(subset_names(&s, "/**/mtu"), format!("ifs(if({ENTRY}))"));
    assert_eq!(
        subset_names(&s, "/**/host"),
        format!("ifs(if({ENTRY})) sys(host)")
    );
    // a choice and a case are no levels of a path
    assert_eq!(
        subset_names(&s, "/ifs/if/*/auto"),
        "ifs(if(name how(b(auto))))"
    );
    // a list in a list
    assert_eq!(
        subset_names(&s, "/ifs/if/*/addr/*/note"),
        "ifs(if(name addr(ip port note)))"
    );
    // the values of a leaf-list
    assert_eq!(subset_names(&s, "/ifs/if/*/tag/*"), "ifs(if(name tag))");
    assert_eq!(subset_names(&s, "/sys/host"), "sys(host)");
    assert_eq!(subset_names(&s, "/*/host"), "sys(host)");
}

#[test]
fn a_pattern_that_matches_no_node_gives_an_empty_subset() {
    let s = schema("none");
    for pattern in ["/none", "/ifs/none", "/sys/host/deep", "/ifs/if/*/mtu/deep"] {
        assert_eq!(subset_names(&s, pattern), "", "{pattern}");
        let peer = SchemaSet::from_subset(&s.subset(pattern).unwrap()).unwrap();
        assert!(check(&peer, "/sys/host", "a").is_err(), "{pattern}");
    }
    assert!(s.subset("no-slash").is_err());
}

#[test]
fn a_node_on_the_way_has_no_type_and_no_other_child() {
    let s = schema("way");
    let peer = SchemaSet::from_subset(&s.subset("/ifs/if/*/mtu").unwrap()).unwrap();
    assert_eq!(check(&peer, "/ifs/if[name=e0]/mtu", "1500"), Ok(()));
    assert!(check(&peer, "/ifs/if[name=e0]/mtu", "1").is_err());
    // the key of the path is checked with the type of the key leaf
    assert!(check(&peer, "/ifs/if[name=much-too-long]/mtu", "1500").is_err());
    let (tag, path, ..) = check(&peer, "/ifs/if[name=e0]/mode", "trunk").unwrap_err();
    assert_eq!(
        (tag.as_str(), path.as_str()),
        ("unknown-element", "/ifs/if[name=e0]/mode")
    );
}

#[test]
fn a_subset_has_the_fields_of_each_node_kind() {
    let s = schema("fields");
    let subset = s.subset("/**").unwrap();
    let yaml = subset.to_yaml();
    let peer = SchemaSet::from_subset(&Node::from_yaml(&yaml).unwrap()).unwrap();
    // the text of a subset gives the same subset again
    assert_eq!(peer.subset("/**").unwrap().to_yaml(), yaml);
    let nodes = subset.get("nodes").unwrap();
    let ifs = nodes.get("0").unwrap();
    assert_eq!(ifs.get("module").and_then(Node::as_str), Some("m"));
    assert_eq!(ifs.get("kind").and_then(Node::as_str), Some("container"));
    assert!(ifs.get("presence").is_none() && ifs.get("config").is_none());
    let list = ifs.get("children").unwrap().get("0").unwrap();
    assert!(list.get("module").is_none(), "the module of the parent");
    assert_eq!(list.get("kind").and_then(Node::as_str), Some("list"));
    assert_eq!(list.get("keys").unwrap().to_yaml().trim(), "- name");
    let child = |name: &str| {
        let found = list.get("children").unwrap().children();
        let mut found = found.filter(|(_, n)| n.get("name").and_then(Node::as_str) == Some(name));
        found.next().unwrap().1.clone()
    };
    let field = |n: &Node, key: &str| n.get(key).map(|v| v.to_yaml().trim().to_owned());
    assert_eq!(field(&child("tag"), "ordered_by").as_deref(), Some("user"));
    assert_eq!(field(&child("tag"), "kind").as_deref(), Some("leaf-list"));
    assert_eq!(field(&child("how"), "kind").as_deref(), Some("choice"));
    let ty = |name: &str| child(name).get("type").unwrap().clone();
    assert_eq!(field(&ty("mtu"), "base").as_deref(), Some("uint16"));
    assert_eq!(field(&ty("load"), "name").as_deref(), Some("half"));
    assert_eq!(ty("load").get("range").unwrap().children().count(), 2);
    assert_eq!(field(&ty("ratio"), "fraction_digits").as_deref(), Some("2"));
    assert_eq!(ty("either").get("union").unwrap().children().count(), 2);
    // an identityref has the names that it accepts, and no base
    let names = field(&ty("kind"), "identities").unwrap();
    assert!(
        names.contains("- cat") && names.contains("- m:cat"),
        "{names}"
    );
    assert!(
        !names.contains("plant") && !names.contains("animal"),
        "{names}"
    );
    // a leafref has the type of the leaf that it points to
    let target = ty("peer").get("target").unwrap().clone();
    assert_eq!(field(&target, "base").as_deref(), Some("uint16"));
    let sys = nodes.get("1").unwrap();
    assert_eq!(field(sys, "presence").as_deref(), Some("true"));
    let up = sys.get("children").unwrap().get("1").unwrap();
    assert_eq!(field(up, "config").as_deref(), Some("false"));
}

#[test]
fn a_subset_that_is_not_right_is_refused() {
    let ok = "nodes:\n  - {name: a, module: m, kind: leaf, type: {base: uint8}}\n";
    assert!(SchemaSet::from_subset(&Node::from_yaml(ok).unwrap()).is_ok());
    let bad = [
        ("nodes: 3\n", "nodes"),
        ("nodes:\n  - {module: m, kind: leaf, type: {base: uint8}}\n", "name"),
        ("nodes:\n  - {name: a, kind: leaf, type: {base: uint8}}\n", "module"),
        ("nodes:\n  - {name: a, module: m, kind: tree}\n", "tree"),
        ("nodes:\n  - {name: a, module: m, kind: leaf}\n", "type"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, type: {base: uint9}}\n", "uint9"),
        (
            "nodes:\n  - {name: a, module: m, kind: leaf, type: {base: uint8, range: [[[1]]]}}\n",
            "range",
        ),
        (
            "nodes:\n  - {name: a, module: m, kind: leaf, type: {base: uint8, range: [[[x, 2]]]}}\n",
            "x",
        ),
        ("nodes:\n  - {name: a, module: m, kind: list, keys: 3}\n", "keys"),
        ("nodes:\n  - {name: a, module: m, kind: list, max: many}\n", "max"),
        // each other refusal of a subset
        ("3\n", "not a mapping"),
        ("nodes:\n  - 3\n", "a node is not a mapping"),
        ("nodes:\n  - {name: [a], module: m, kind: container}\n", "`name` is not a text"),
        ("nodes:\n  - {name: a, module: m}\n", "has no `kind`"),
        ("nodes:\n  - {name: a, module: m, kind: container, presence: 3}\n", "`presence: 3`"),
        ("nodes:\n  - {name: a, module: m, kind: container, config: 3}\n", "`config: 3`"),
        ("nodes:\n  - {name: a, module: m, kind: container, when: 3}\n", "`when: 3`"),
        ("nodes:\n  - {name: a, module: m, kind: list, keys: [[k]]}\n", "an item of `keys`"),
        ("nodes:\n  - {name: a, module: m, kind: list, ordered_by: time}\n", "`ordered_by: time`"),
        ("nodes:\n  - {name: a, module: m, kind: list, unique: [a]}\n", "an item of `unique`"),
        ("nodes:\n  - {name: a, module: m, kind: list, min: few}\n", "`min: few`"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, type: {range: [[[1, 2]]]}}\n", "no `base`"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, type: {base: uint8, range: [[1, 2]]}}\n", "levels with pairs"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, type: {base: string, length: [[[a, 2]]]}}\n", "number of `length`"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, type: {base: string, pattern: [{invert: true}]}}\n", "no `re`"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, type: {base: string, pattern: [{re: a, invert: 3}]}}\n", "`invert: 3`"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, type: {base: string, noncharacters: keep}}\n", "`noncharacters: keep`"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, type: {base: union, union: [{base: uint9}]}}\n", "uint9"),
        ("nodes:\n  - {name: a, module: m, kind: leaf, mandatory: 3, type: {base: uint8}}\n", "`mandatory: 3`"),
    ];
    for (text, word) in bad {
        let e = SchemaSet::from_subset(&Node::from_yaml(text).unwrap()).unwrap_err();
        assert!(e.to_string().contains(word), "{text}: {e}");
    }
}

#[test]
fn a_long_pattern_gives_its_subset_in_a_short_time() {
    let s = schema("long");
    let start = std::time::Instant::now();
    // a run of `**` is one `**`
    let run = format!("{}/host", "/**".repeat(800));
    assert_eq!(subset_names(&s, &run), subset_names(&s, "/**/host"));
    // the longest pattern: `**` and a name, 32 times
    let long = "/**/x".repeat(32);
    assert_eq!(subset_names(&s, &long), "");
    assert_eq!(subset_names(&s, "/sys/**/**/host"), "sys(host)");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    // one level more is refused
    assert!(s.subset(&"/a".repeat(65)).is_err());
}
