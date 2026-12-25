//! The YAML dump of a tree gives the same tree when it is read again. The file of the storage
//! peer depends on this (docs/storage-peer-design.md).

use ydb::{Node, Ydb};

const TEXTS: &[&str] = &[
    "",
    " ",
    "  lead",
    "trail  ",
    "007",
    "1e3",
    "true",
    "False",
    "yes",
    "null",
    "Null",
    "~",
    "{}",
    "[]",
    "{a: 1}",
    "- x",
    "a: b",
    "a #b",
    "#c",
    "&anchor",
    "*alias",
    "!tag",
    "!!str x",
    "!ydb!delete",
    "%TAG",
    "---",
    "...",
    "|",
    ">",
    "@",
    "`",
    "\"quoted\"",
    "'single'",
    "back\\slash",
    "two\nlines",
    "ends with newline\n",
    "\nstarts",
    "\n\n",
    "tab\there",
    "cr\r\nlf",
    "nul\0byte",
    "bell\u{7}",
    "del\u{7f}",
    "next\u{85}line",
    "sep\u{2028}line",
    "\u{feff}bom",
    "nonchar\u{fffe}",
    "한글 값",
    "emoji 🎉",
    "key with: colon and # hash",
    "<<",
    "=",
    "?",
    ": ",
    "-",
    "!ydb!list:name",
    "tag:github.com,2000:x",
];

/// Dump, read into an empty tree, and compare.
fn back(db: &Ydb) -> Result<(), String> {
    let text = db.root().to_yaml();
    let mut read = Ydb::new("r");
    read.write(&text).map_err(|e| format!("{e} in {text:?}"))?;
    // equality ignores the order of an ordered mapping, so the dumps must be equal too
    if read.root() == db.root() && read.root().to_yaml() == text {
        Ok(())
    } else {
        Err(format!("{text:?} read as {:?}", read.root().to_yaml()))
    }
}

#[test]
fn each_text_comes_back_as_a_value_a_key_and_an_entry() {
    let mut bad = Vec::new();
    for t in TEXTS {
        let mut value = Node::map();
        value.insert("k".to_string(), Node::scalar(t.to_string()));
        let mut key = Node::map();
        key.insert(t.to_string(), Node::scalar("v".to_string()));
        let mut seq = Node::seq();
        seq.push(Node::scalar(t.to_string()));
        for (what, node) in [("value", value), ("key", key), ("entry", seq)] {
            let mut db = Ydb::new("w");
            db.put("/x", node).unwrap();
            if let Err(e) = back(&db) {
                bad.push(format!("{what} {t:?}: {e}"));
            }
        }
    }
    assert!(bad.is_empty(), "{}\n{}", bad.len(), bad.join("\n"));
}

#[test]
fn shapes_come_back() {
    let mut bad = Vec::new();
    for (path, node) in [
        ("/empty_map", Node::map()),
        ("/empty_seq", Node::seq()),
        ("/empty_omap", Node::omap()),
        ("/null", Node::null()),
    ] {
        let mut db = Ydb::new("w");
        db.put(path, node).unwrap();
        if let Err(e) = back(&db) {
            bad.push(format!("{path}: {e}"));
        }
    }
    let mut db = Ydb::new("w");
    db.set("/ports/port[name=b]/mtu", "2").unwrap();
    db.set("/ports/port[name=a]/mtu", "1").unwrap();
    db.write("o: !!omap [z: 1, a: 2]\nb: !!binary aGk=\nu: !mine x\nm: !unit {v: 1}\ns: [[], {}, [1, [2]]]\n")
        .unwrap();
    if let Err(e) = back(&db) {
        bad.push(format!("lists and tags: {e}"));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// The entries of an `ordered-by user` list keep the order in which they were written.
#[test]
fn a_user_ordered_list_keeps_its_order() {
    let mut db = Ydb::new("w");
    db.define_list("/acl", &["name"], true).unwrap();
    for name in ["z", "a", "m"] {
        db.set(&format!("/acl[name={name}]/v"), "1").unwrap();
    }
    assert_eq!(back(&db), Ok(()));
    let text = db.root().to_yaml();
    assert!(text.find("name: z") < text.find("name: a"), "{text}");
}
