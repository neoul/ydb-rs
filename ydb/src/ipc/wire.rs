//! Wire YAML: the fixed subset of YAML in which IPC messages are written
//! (docs/ipc-design.md, "Wire YAML").
//!
//! One message is one YAML document. [`parse`] reads it from the event stream
//! of `yaml-rust2` and refuses what the subset does not allow: a byte order
//! mark, anchors, aliases and merge keys, several documents, duplicate keys,
//! keys that are not scalars, and input over the limits. Every scalar is a
//! string; the field that holds it says how to read it. [`emit`] writes a
//! value back in the same subset.

use std::collections::HashSet;
use std::fmt;

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::Marker;

/// A value of the wire subset: a string, a list or a mapping that keeps the
/// order of its keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Value {
    Scalar(String),
    List(Vec<Value>),
    Map(Vec<(String, Value)>),
    /// A list or a mapping with a `!ydb!` tag, for example `!ydb!list:name`. Only a
    /// payload has it (docs/local-data-design.md).
    Tagged(String, Box<Value>),
}

impl Value {
    /// A scalar from anything that prints.
    pub(crate) fn scalar(s: impl ToString) -> Value {
        Value::Scalar(s.to_string())
    }

    /// The value of `key` in a mapping.
    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The text of a scalar.
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Value::Scalar(s) => Some(s),
            _ => None,
        }
    }

    /// The value without its tags, at each level.
    pub(crate) fn untagged(&self) -> Value {
        match self {
            Value::Scalar(_) => self.clone(),
            Value::List(l) => Value::List(l.iter().map(Value::untagged).collect()),
            Value::Map(m) => Value::Map(m.iter().map(|(k, v)| (k.clone(), v.untagged())).collect()),
            Value::Tagged(_, v) => v.untagged(),
        }
    }

    /// True if the value has a tag at some level.
    pub(crate) fn has_tag(&self) -> bool {
        match self {
            Value::Scalar(_) => false,
            Value::List(l) => l.iter().any(Value::has_tag),
            Value::Map(m) => m.iter().any(|(_, v)| v.has_tag()),
            Value::Tagged(..) => true,
        }
    }

    /// How deep the lists and the mappings of the value nest. A scalar has the depth 0.
    pub(crate) fn depth(&self) -> usize {
        match self {
            Value::Scalar(_) => 0,
            Value::List(l) => 1 + l.iter().map(Value::depth).max().unwrap_or(0),
            Value::Map(m) => 1 + m.iter().map(|(_, v)| v.depth()).max().unwrap_or(0),
            Value::Tagged(_, v) => v.depth(),
        }
    }

    /// The items of a list.
    pub(crate) fn as_list(&self) -> Option<&[Value]> {
        match self {
            Value::List(l) => Some(l),
            _ => None,
        }
    }
}

/// Limits applied while reading one message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    /// Most bytes of text.
    pub bytes: usize,
    /// Deepest nesting of lists and mappings.
    pub depth: usize,
    /// Most nodes (scalars, lists and mappings together).
    pub nodes: usize,
    /// Accept the `!ydb!` tag of a list or a mapping. Only a peer does, for the payloads
    /// of the hub.
    pub tags: bool,
    /// Accept the tag `!ydb!presence` of a mapping too. Only a peer does, for the content
    /// of a `check` and an `apply`.
    pub presence: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            bytes: 1 << 20,
            depth: 64,
            nodes: 100_000,
            tags: false,
            presence: false,
        }
    }
}

impl Limits {
    /// The limits after the handshake: `max_frame` bounds the message. A node needs at least
    /// one byte of text, so no smaller limit on the number of nodes applies.
    pub(crate) fn frame(max_frame: usize) -> Self {
        Limits {
            bytes: max_frame,
            nodes: max_frame,
            ..Limits::default()
        }
    }

    /// The same limits, and the tags of the lists are accepted.
    pub(crate) fn with_tags(self) -> Self {
        Limits { tags: true, ..self }
    }

    /// The same limits, and each tag that the hub sends to an owner is accepted: those of
    /// the lists and that of a container with presence.
    pub(crate) fn with_owner_tags(self) -> Self {
        Limits {
            tags: true,
            presence: true,
            ..self
        }
    }
}

/// Why a text is not a wire YAML message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Rejected {
    TooLarge,
    ByteOrderMark,
    Syntax(String),
    /// Not exactly one document.
    Documents(usize),
    Anchor,
    Alias,
    /// A mapping key that is not a scalar (`? [a, b]`).
    ComplexKey,
    DuplicateKey(String),
    Depth,
    Nodes,
    /// A tag where none is allowed, or a tag that is not a `!ydb!` tag of a list.
    Tag,
}

impl fmt::Display for Rejected {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Rejected::TooLarge => write!(f, "message is too large"),
            Rejected::ByteOrderMark => write!(f, "byte order mark is not allowed"),
            Rejected::Syntax(e) => write!(f, "not valid YAML: {e}"),
            Rejected::Documents(n) => write!(f, "expected one document, found {n}"),
            Rejected::Anchor => write!(f, "anchors are not allowed"),
            Rejected::Alias => write!(f, "aliases are not allowed"),
            Rejected::ComplexKey => write!(f, "mapping keys must be scalars"),
            Rejected::DuplicateKey(k) => write!(f, "duplicate key `{k}`"),
            Rejected::Depth => write!(f, "nesting is too deep"),
            Rejected::Nodes => write!(f, "too many nodes"),
            Rejected::Tag => write!(f, "this tag is not allowed"),
        }
    }
}

impl std::error::Error for Rejected {}

/// The `!ydb!` tags that a message can have: those of a list and of a leaf-list.
const LIST_TAGS: [&str; 4] = ["list:", "user-list:", "leaf-list", "user-leaf-list"];

/// The `!ydb!` tag of the mapping of a container with presence. Only `check` and `apply`
/// have it (docs/transaction-design.md).
const PRESENCE: &str = "presence";

/// The tag as the tree writes it (`!ydb!list:name`), if a message can have it on a
/// sequence (`is_seq`) or on a mapping.
fn list_tag(t: &Tag, is_seq: bool, presence: bool) -> Option<String> {
    let name = format!("{}{}", t.handle, t.suffix);
    let name = name.strip_prefix(crate::yaml::YDB_PREFIX)?;
    if name == PRESENCE {
        return (presence && !is_seq).then(|| format!("!ydb!{name}"));
    }
    let known = LIST_TAGS.iter().any(|k| {
        if k.ends_with(':') {
            name.starts_with(k)
        } else {
            name == *k
        }
    });
    known.then(|| format!("!ydb!{name}"))
}

enum Frame {
    List(Vec<Value>),
    Map {
        entries: Vec<(String, Value)>,
        /// The keys seen, to find a duplicate without a search of `entries`.
        seen: HashSet<String>,
        /// The key waiting for its value.
        key: Option<String>,
        /// Next scalar is a key.
        expect_key: bool,
    },
}

struct Reader {
    limits: Limits,
    stack: Vec<Frame>,
    /// The tag of each frame of `stack`.
    tags: Vec<Option<String>>,
    root: Option<Value>,
    documents: usize,
    nodes: usize,
    error: Option<Rejected>,
}

impl Reader {
    fn fail(&mut self, e: Rejected) {
        if self.error.is_none() {
            self.error = Some(e);
        }
    }

    fn count(&mut self) -> bool {
        self.nodes += 1;
        if self.nodes > self.limits.nodes {
            self.fail(Rejected::Nodes);
            return false;
        }
        true
    }

    /// Hand a finished value to the collection that is being built.
    fn put(&mut self, v: Value) {
        match self.stack.last_mut() {
            None => self.root = Some(v),
            Some(Frame::List(l)) => l.push(v),
            Some(Frame::Map {
                entries,
                key,
                expect_key,
                ..
            }) => {
                if let Some(k) = key.take() {
                    entries.push((k, v));
                    *expect_key = true;
                } else {
                    // A list or mapping where a key was expected.
                    self.error.get_or_insert(Rejected::ComplexKey);
                }
            }
        }
    }

    fn start(&mut self, anchor: usize, tag: Option<Tag>, is_seq: bool) {
        if anchor != 0 {
            return self.fail(Rejected::Anchor);
        }
        let tag = match tag {
            None => None,
            Some(t) => {
                match list_tag(&t, is_seq, self.limits.presence).filter(|_| self.limits.tags) {
                    Some(t) => Some(t),
                    None => return self.fail(Rejected::Tag),
                }
            }
        };
        if !self.open() {
            return;
        }
        self.tags.push(tag);
        self.stack.push(if is_seq {
            Frame::List(Vec::new())
        } else {
            Frame::Map {
                entries: Vec::new(),
                seen: HashSet::new(),
                key: None,
                expect_key: true,
            }
        });
    }

    fn open(&mut self) -> bool {
        if !self.count() {
            return false;
        }
        // A nested collection cannot be a key.
        if let Some(Frame::Map {
            expect_key: true, ..
        }) = self.stack.last()
        {
            self.fail(Rejected::ComplexKey);
            return false;
        }
        if self.stack.len() >= self.limits.depth {
            self.fail(Rejected::Depth);
            return false;
        }
        true
    }
}

impl MarkedEventReceiver for Reader {
    fn on_event(&mut self, ev: Event, _mark: Marker) {
        if self.error.is_some() {
            return;
        }
        match ev {
            Event::DocumentStart => {
                self.documents += 1;
                if self.documents > 1 {
                    self.fail(Rejected::Documents(self.documents));
                }
            }
            Event::Alias(_) => self.fail(Rejected::Alias),
            Event::Scalar(text, _style, anchor, tag) => {
                if anchor != 0 {
                    return self.fail(Rejected::Anchor);
                }
                if tag.is_some() {
                    return self.fail(Rejected::Tag);
                }
                if !self.count() {
                    return;
                }
                if let Some(Frame::Map {
                    seen,
                    key,
                    expect_key,
                    ..
                }) = self.stack.last_mut()
                {
                    if *expect_key {
                        if text == "<<" {
                            // A merge key would copy another mapping into this one.
                            return self.fail(Rejected::Alias);
                        }
                        if !seen.insert(text.clone()) {
                            return self.fail(Rejected::DuplicateKey(text));
                        }
                        *key = Some(text);
                        *expect_key = false;
                        return;
                    }
                }
                self.put(Value::Scalar(text));
            }
            Event::SequenceStart(anchor, tag) => self.start(anchor, tag, true),
            Event::MappingStart(anchor, tag) => self.start(anchor, tag, false),
            Event::SequenceEnd | Event::MappingEnd => {
                let v = match self.stack.pop() {
                    Some(Frame::List(l)) => Value::List(l),
                    Some(Frame::Map { entries, .. }) => Value::Map(entries),
                    None => return,
                };
                let v = match self.tags.pop().flatten() {
                    Some(tag) => Value::Tagged(tag, Box::new(v)),
                    None => v,
                };
                self.put(v);
            }
            Event::Nothing | Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => {}
        }
    }
}

/// Read one message. The text is checked against the subset and the limits;
/// the first problem is returned.
pub(crate) fn parse(text: &str, limits: &Limits) -> Result<Value, Rejected> {
    if text.len() > limits.bytes {
        return Err(Rejected::TooLarge);
    }
    if text.starts_with('\u{feff}') {
        return Err(Rejected::ByteOrderMark);
    }
    let mut r = Reader {
        limits: *limits,
        stack: Vec::new(),
        tags: Vec::new(),
        root: None,
        documents: 0,
        nodes: 0,
        error: None,
    };
    let mut parser = Parser::new_from_str(text);
    let loaded = parser.load(&mut r, true);
    if let Some(e) = r.error {
        return Err(e);
    }
    loaded.map_err(|e| Rejected::Syntax(e.to_string()))?;
    if r.documents != 1 {
        return Err(Rejected::Documents(r.documents));
    }
    r.root
        .ok_or_else(|| Rejected::Syntax("the document is empty".into()))
}

/// True if `s` can be written without quotes and is read back as the same
/// text (it does not look like another YAML type or start with an indicator).
fn is_plain(s: &str) -> bool {
    const WORDS: [&str; 12] = [
        "true", "false", "null", "yes", "no", "on", "off", "y", "n", "~", "True", "False",
    ];
    if s.is_empty() || WORDS.contains(&s) {
        return false;
    }
    let first = s.chars().next().unwrap();
    if !(first.is_ascii_alphabetic() || first == '_' || first == '/') {
        return false;
    }
    s.chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':'))
        && !s.ends_with(':')
}

fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c == '\u{7f}' || c == '\u{feff}' => {
                out.push_str(&format!("\\u{:04x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn scalar(s: &str, out: &mut String) {
    // Numbers are written plain: the reader takes every scalar as text anyway.
    if is_plain(s) || (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
        out.push_str(s);
    } else {
        quote(s, out);
    }
}

fn emit_into(v: &Value, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match v {
        Value::Tagged(tag, inner) => {
            out.push_str(tag);
            match &**inner {
                Value::List(l) if !l.is_empty() => emit_into(inner, indent, out),
                Value::Map(m) if !m.is_empty() => emit_into(inner, indent, out),
                _ => {
                    out.push(' ');
                    emit_into(inner, indent, out);
                }
            }
        }
        Value::Scalar(s) => {
            scalar(s, out);
            out.push('\n');
        }
        Value::List(l) if l.is_empty() => out.push_str("[]\n"),
        Value::Map(m) if m.is_empty() => out.push_str("{}\n"),
        Value::List(l) => {
            out.push('\n');
            for item in l {
                out.push_str(&pad);
                out.push_str("- ");
                emit_item(item, indent + 1, out);
            }
        }
        Value::Map(m) => {
            out.push('\n');
            for (k, val) in m {
                out.push_str(&pad);
                scalar(k, out);
                out.push(':');
                emit_value_after_key(val, indent + 1, out);
            }
        }
    }
}

fn emit_value_after_key(v: &Value, indent: usize, out: &mut String) {
    match v {
        Value::Scalar(_) => {
            out.push(' ');
            emit_into(v, indent, out);
        }
        Value::List(l) if l.is_empty() => {
            out.push(' ');
            emit_into(v, indent, out);
        }
        Value::Map(m) if m.is_empty() => {
            out.push(' ');
            emit_into(v, indent, out);
        }
        Value::Tagged(..) => {
            out.push(' ');
            emit_into(v, indent, out);
        }
        _ => emit_into(v, indent, out),
    }
}

/// An entry of a list after its `- `.
fn emit_item(v: &Value, indent: usize, out: &mut String) {
    match v {
        Value::Map(m) if !m.is_empty() => {
            // The first pair follows the dash; the others line up under it.
            let pad = "  ".repeat(indent);
            for (i, (k, val)) in m.iter().enumerate() {
                if i > 0 {
                    out.push_str(&pad);
                }
                scalar(k, out);
                out.push(':');
                emit_value_after_key(val, indent + 1, out);
            }
        }
        Value::List(l) if !l.is_empty() => {
            // A list inside a list: `- - a` and the next entries under the first.
            let pad = "  ".repeat(indent);
            for (i, item) in l.iter().enumerate() {
                if i > 0 {
                    out.push_str(&pad);
                }
                out.push_str("- ");
                emit_item(item, indent + 1, out);
            }
        }
        _ => emit_into(v, indent, out),
    }
}

/// Write `v` as one wire YAML document.
pub(crate) fn emit(v: &Value) -> String {
    let mut out = String::new();
    if v.has_tag() {
        out.push_str(&format!("%TAG !ydb! {}\n---\n", crate::yaml::YDB_PREFIX));
    }
    match v {
        Value::Map(m) if !m.is_empty() => {
            for (k, val) in m {
                scalar(k, &mut out);
                out.push(':');
                emit_value_after_key(val, 1, &mut out);
            }
        }
        _ => emit_into(v, 0, &mut out),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Value {
        parse(text, &Limits::default()).unwrap_or_else(|e| panic!("{text:?}: {e}"))
    }

    fn rejected(text: &str) -> Rejected {
        parse(text, &Limits::default()).expect_err(text)
    }

    #[test]
    fn a_block_and_a_flow_message_are_read_as_the_same_strings() {
        let block =
            ok("type: hello\nproto:\n  min: 1\n  max: 2\nroles:\n  - provider\n  - consumer\n");
        let flow = ok("{type: hello, proto: {min: 1, max: 2}, roles: [provider, consumer]}");
        assert_eq!(block, flow);
        assert_eq!(block.get("type").unwrap().as_str(), Some("hello"));
        assert_eq!(
            block.get("proto").unwrap().get("max").unwrap().as_str(),
            Some("2")
        );
        assert_eq!(block.get("roles").unwrap().as_list().unwrap().len(), 2);
    }

    #[test]
    fn scalars_are_text_whatever_yaml_would_make_of_them() {
        let v = ok("a: no\nb: 0x64\nc: 1e3\nd: null\ne: 'null'\nf: 007\ng: ~\n");
        for (k, t) in [
            ("a", "no"),
            ("b", "0x64"),
            ("c", "1e3"),
            ("d", "null"),
            ("e", "null"),
            ("f", "007"),
        ] {
            assert_eq!(v.get(k).unwrap().as_str(), Some(t), "{k}");
        }
    }

    #[test]
    fn json_is_read_as_wire_yaml() {
        let v = ok(r#"{"type":"ping","mid":"3","list":[],"map":{},"s":"a\"b\n"}"#);
        assert_eq!(v.get("s").unwrap().as_str(), Some("a\"b\n"));
        assert_eq!(v.get("list").unwrap(), &Value::List(vec![]));
        assert_eq!(v.get("map").unwrap(), &Value::Map(vec![]));
    }

    #[test]
    fn duplicate_keys_are_refused_but_the_same_key_in_two_mappings_is_not() {
        assert_eq!(rejected("a: 1\na: 2\n"), Rejected::DuplicateKey("a".into()));
        assert_eq!(
            rejected("{a: 1, \"a\": 2}"),
            Rejected::DuplicateKey("a".into())
        );
        assert_eq!(
            rejected("m:\n  x: 1\n  y: 2\n  x: 3\n"),
            Rejected::DuplicateKey("x".into())
        );
        ok("a: {x: 1}\nb: {x: 2}\nl:\n  - x: 1\n  - x: 2\n");
    }

    #[test]
    fn keys_that_are_not_scalars_are_refused() {
        assert_eq!(rejected("? [a, b]\n: 1\n"), Rejected::ComplexKey);
        assert_eq!(rejected("? {a: 1}\n: 1\n"), Rejected::ComplexKey);
    }

    #[test]
    fn anchors_aliases_and_merge_keys_are_refused() {
        assert_eq!(rejected("a: &x 1\nb: 2\n"), Rejected::Anchor);
        assert_eq!(rejected("a: &x [1]\nb: *x\n"), Rejected::Anchor);
        assert_eq!(
            rejected("base: {x: 1}\nd:\n  <<: {y: 2}\n"),
            Rejected::Alias
        );
        assert_eq!(rejected("- &a x\n- *a\n"), Rejected::Anchor);
    }

    #[test]
    fn a_tagged_value_is_refused() {
        // A shorthand handle is not declared in a wire message: the parser refuses it.
        assert!(matches!(
            rejected("a: !ydb!uint16 5\n"),
            Rejected::Syntax(_)
        ));
        assert_eq!(rejected("a: !<tag:x,2000:y> 5\n"), Rejected::Tag);
    }

    fn tagged(text: &str) -> Result<Value, Rejected> {
        parse(text, &Limits::default().with_tags())
    }

    #[test]
    fn a_list_tag_is_read_and_written_when_tags_are_accepted() {
        let list = |keys: &str, v| Value::Tagged(format!("!ydb!list:{keys}"), Box::new(v));
        let entry =
            |k: &str, v: Value| Value::Map(vec![(k.into(), Value::scalar("a")), ("in".into(), v)]);
        let inner = list(
            "ip",
            Value::List(vec![Value::Map(vec![("ip".into(), Value::scalar("1"))])]),
        );
        let leaves = Value::Tagged("!ydb!leaf-list".into(), Box::new(Value::List(vec![])));
        let v = Value::Map(vec![
            ("kind".into(), Value::scalar("change")),
            (
                "payload".into(),
                Value::Map(vec![
                    (
                        "if".into(),
                        list("name", Value::List(vec![entry("name", inner)])),
                    ),
                    ("tag".into(), leaves),
                    ("top".into(), list("a;b", Value::Map(vec![]))),
                ]),
            ),
        ]);
        let text = emit(&v);
        assert!(text.starts_with("%TAG !ydb! "), "{text}");
        assert!(text.contains("if: !ydb!list:name\n"), "{text}");
        assert_eq!(tagged(&text).unwrap(), v, "{text}");
        assert!(!emit(&v.untagged()).contains('!'));
        assert!(!v.untagged().has_tag());
    }

    #[test]
    fn a_tag_is_refused_where_it_is_not_accepted_or_not_of_a_list() {
        let head = format!("%TAG !ydb! {}\n---\n", crate::yaml::YDB_PREFIX);
        let list = format!("{head}a: !ydb!list:name []\n");
        assert!(tagged(&list).is_ok());
        assert_eq!(rejected(&list), Rejected::Tag);
        for bad in [
            "a: !ydb!uint16 5\n",
            "a: !ydb!anydata {}\n",
            "a: !ydb!listx []\n",
        ] {
            assert_eq!(
                tagged(&format!("{head}{bad}")).unwrap_err(),
                Rejected::Tag,
                "{bad}"
            );
        }
        assert_eq!(
            tagged("a: !<tag:x,2000:list:name> []\n").unwrap_err(),
            Rejected::Tag
        );
    }

    #[test]
    fn the_tag_of_a_presence_container_is_read_and_written_on_a_mapping() {
        let head = format!("%TAG !ydb! {}\n---\n", crate::yaml::YDB_PREFIX);
        let presence = |v| Value::Tagged("!ydb!presence".into(), Box::new(v));
        let level = Value::Map(vec![("level".into(), Value::scalar("3"))]);
        let v = Value::Map(vec![
            ("log".into(), presence(level)),
            ("ssh".into(), presence(Value::Map(vec![]))),
        ]);
        let text = emit(&v);
        assert!(text.contains("log: !ydb!presence\n"), "{text}");
        assert!(text.contains("ssh: !ydb!presence {}\n"), "{text}");
        let owner = Limits::default().with_owner_tags();
        assert_eq!(parse(&text, &owner).unwrap(), v, "{text}");
        // Not where tags are not accepted. Not where only the tags of the lists are: the
        // hub reads an edit so. Not on a list and not on a leaf.
        let on_map = format!("{head}a: !ydb!presence {{}}\n");
        assert_eq!(rejected(&on_map), Rejected::Tag);
        assert_eq!(tagged(&on_map).unwrap_err(), Rejected::Tag);
        for bad in ["a: !ydb!presence []\n", "a: !ydb!presence 5\n"] {
            let r = parse(&format!("{head}{bad}"), &owner);
            assert_eq!(r.unwrap_err(), Rejected::Tag, "{bad}");
        }
        // the tags of the lists are accepted with it
        let list = format!("{head}a: !ydb!list:name []\n");
        assert!(parse(&list, &owner).is_ok());
    }

    #[test]
    fn exactly_one_document_is_accepted() {
        assert_eq!(rejected("a: 1\n---\nb: 2\n"), Rejected::Documents(2));
        assert!(matches!(
            rejected(""),
            Rejected::Documents(0) | Rejected::Syntax(_)
        ));
        ok("---\na: 1\n...\n");
    }

    #[test]
    fn a_byte_order_mark_and_bad_syntax_are_refused() {
        assert_eq!(rejected("\u{feff}a: 1\n"), Rejected::ByteOrderMark);
        assert!(matches!(rejected("a: [1, 2\n"), Rejected::Syntax(_)));
        assert!(matches!(rejected("a: b: c\n"), Rejected::Syntax(_)));
    }

    #[test]
    fn size_depth_and_node_limits_are_enforced() {
        let small = Limits {
            bytes: 20,
            depth: 3,
            nodes: 6,
            tags: false,
            presence: false,
        };
        assert_eq!(
            parse("a: 1234567890123456789012345\n", &small),
            Err(Rejected::TooLarge)
        );
        assert_eq!(parse("[[[[1]]]]", &small), Err(Rejected::Depth));
        assert_eq!(
            parse(
                "[1, 2, 3, 4, 5, 6, 7]",
                &Limits {
                    bytes: 100,
                    ..small
                }
            ),
            Err(Rejected::Nodes)
        );
        assert!(parse("[[[1]]]", &small).is_ok());
        // Very deep nesting is refused by depth or by the parser, never a crash.
        let deep = "[".repeat(100_000);
        assert!(parse(
            &deep,
            &Limits {
                bytes: 200_000,
                ..Limits::default()
            }
        )
        .is_err());
    }

    #[test]
    fn what_is_emitted_is_read_back_unchanged() {
        let v = Value::Map(vec![
            ("type".into(), Value::scalar("hello")),
            ("name".into(), Value::scalar("fan-agent")),
            ("odd".into(), Value::scalar("a: b # c \"d\"\n\tend")),
            (
                "words".into(),
                Value::List(vec![
                    Value::scalar("yes"),
                    Value::scalar("null"),
                    Value::scalar("7"),
                ]),
            ),
            ("empty_list".into(), Value::List(vec![])),
            ("empty_map".into(), Value::Map(vec![])),
            ("empty".into(), Value::scalar("")),
            (
                "proto".into(),
                Value::Map(vec![
                    ("min".into(), Value::scalar(1)),
                    ("max".into(), Value::scalar(2)),
                ]),
            ),
            (
                "datastores".into(),
                Value::List(vec![
                    Value::Map(vec![
                        ("name".into(), Value::scalar("main")),
                        ("write_permission".into(), Value::scalar("owner")),
                    ]),
                    Value::Map(vec![
                        ("name".into(), Value::scalar("running")),
                        ("write_permission".into(), Value::scalar("any")),
                        ("schema".into(), Value::scalar("device")),
                    ]),
                ]),
            ),
        ]);
        let text = emit(&v);
        assert_eq!(parse(&text, &Limits::default()).unwrap(), v, "{text}");
    }

    #[test]
    fn the_emitted_text_is_plain_where_it_can_be() {
        let v = Value::Map(vec![
            ("type".into(), Value::scalar("ping")),
            ("name".into(), Value::scalar("fan-agent")),
            ("flag".into(), Value::scalar("no")),
        ]);
        assert_eq!(emit(&v), "type: ping\nname: fan-agent\nflag: \"no\"\n");
    }
}
