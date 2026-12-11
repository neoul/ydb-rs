//! YAML input: builds [`Node`]s from the `yaml-rust2` event stream.
//!
//! Supported beyond plain mappings/sequences/scalars: tags (kept verbatim),
//! `!!omap`, `!!set`, anchors and aliases, the `<<` merge key, and the
//! `!ydb!delete` marker (no `%TAG` directive needed).

use std::collections::HashMap;

use yaml_rust2::parser::{Event, MarkedEventReceiver, Parser, Tag};
use yaml_rust2::scanner::{Marker, Scanner, TScalarStyle, Token, TokenType};

use crate::error::{Error, Result};
use crate::node::{Node, Value};

const YAML_PREFIX: &str = "tag:yaml.org,2002:";
pub(crate) const YDB_PREFIX: &str = "tag:github.com/neoul/libydb/";

/// Parse every document in `input`. Empty documents are skipped.
pub(crate) fn parse_documents(input: &str) -> Result<Vec<Node>> {
    // A leading UTF-8 byte order mark is not part of the text (YAML 1.2.2 §5.2); the scanner
    // would read it as the first character of the first key.
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let src = rewrite_ydb_tags(input);
    let mut b = Builder::default();
    let mut parser = Parser::new_from_str(&src);
    parser
        .load(&mut b, true)
        .map_err(|e| Error::Yaml(e.to_string()))?;
    if let Some(e) = b.error {
        return Err(Error::Yaml(e));
    }
    Ok(b.docs)
}

/// `!ydb!name` / `!yang!name` → verbatim tags, so that inputs work with or
/// without `%TAG` directives, in every document.
///
/// Only real tags are rewritten. The text is scanned with the YAML scanner and the
/// places of the `Tag` tokens whose handle is `!ydb!` or `!yang!` are replaced; the same
/// letters inside a quoted or plain string, a block scalar, a key or a comment are data and
/// stay as they are. If the scanner fails, the input is returned unchanged and the parser
/// reports the error.
fn rewrite_ydb_tags(input: &str) -> std::borrow::Cow<'_, str> {
    if !input.contains("!ydb!") && !input.contains("!yang!") {
        return input.into();
    }
    // (character index of the tag, handle, verbatim prefix)
    let mut spots: Vec<(usize, &'static str, &'static str)> = Vec::new();
    let mut scanner = Scanner::new(input.chars());
    loop {
        match scanner.next_token() {
            Ok(Some(Token(mark, TokenType::Tag(handle, _)))) => match handle.as_str() {
                "!ydb!" => spots.push((mark.index(), "!ydb!", YDB_PREFIX)),
                "!yang!" => spots.push((mark.index(), "!yang!", crate::yang::YANG_PREFIX)),
                _ => {}
            },
            Ok(Some(Token(_, TokenType::StreamEnd))) | Ok(None) => break,
            Ok(Some(_)) => {}
            Err(_) => return input.into(),
        }
    }
    if spots.is_empty() {
        return input.into();
    }
    // The scanner gives the place of a tag as a character number; the places come in order,
    // so one walk over the characters turns them into byte offsets without a table.
    let mut chars = input.char_indices();
    let mut seen = 0; // characters taken from `chars`
    let mut out = String::with_capacity(input.len() + 32 * spots.len());
    let mut done = 0;
    for (index, handle, prefix) in spots {
        if index < seen {
            continue;
        }
        let Some((at, _)) = chars.nth(index - seen) else {
            break;
        };
        seen = index + 1;
        if at < done || !input[at..].starts_with(handle) {
            continue;
        }
        let after = &input[at + handle.len()..];
        let end = after
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | ';')))
            .unwrap_or(after.len());
        out.push_str(&input[done..at]);
        out.push_str("!<");
        out.push_str(prefix);
        out.push_str(&after[..end]);
        out.push('>');
        done = at + handle.len() + end;
    }
    out.push_str(&input[done..]);
    out.into()
}

/// Short form of a resolved tag: `!!str`, `!local`, `!ydb!delete` or `!<uri>`.
pub(crate) fn tag_display(t: &Tag) -> String {
    let full = format!("{}{}", t.handle, t.suffix);
    if let Some(s) = full.strip_prefix(YAML_PREFIX) {
        format!("!!{s}")
    } else if let Some(s) = full.strip_prefix(YDB_PREFIX) {
        format!("!ydb!{s}")
    } else if let Some(s) = full.strip_prefix(crate::yang::YANG_PREFIX) {
        format!("!yang!{s}")
    } else if t.handle == "!" || full.starts_with('!') {
        if full.starts_with('!') {
            full
        } else {
            format!("!{full}")
        }
    } else {
        format!("!<{full}>")
    }
}

enum Frame {
    /// A mapping (sorted or ordered) being built.
    Map {
        node: Node,
        key: Option<String>,
        anchor: usize,
    },
    /// A sequence being built.
    Seq { node: Node, anchor: usize },
    /// `!!omap` written as a sequence of single-pair mappings.
    OMapSeq {
        node: Node,
        in_item: bool,
        key: Option<String>,
        anchor: usize,
    },
}

#[derive(Default)]
struct Builder {
    stack: Vec<Frame>,
    docs: Vec<Node>,
    anchors: HashMap<usize, Node>,
    error: Option<String>,
}

impl Builder {
    fn fail(&mut self, msg: impl Into<String>, mark: Marker) {
        if self.error.is_none() {
            self.error = Some(format!(
                "{} at line {} column {}",
                msg.into(),
                mark.line(),
                mark.col() + 1
            ));
        }
    }

    fn finish(&mut self, node: Node, anchor: usize, mark: Marker) {
        if anchor > 0 {
            self.anchors.insert(anchor, node.clone());
        }
        self.add(node, mark);
    }

    fn add(&mut self, node: Node, mark: Marker) {
        let err = match self.stack.last_mut() {
            None => {
                if !(node.is_scalar() && node.is_empty() && node.tag.is_none()) {
                    self.docs.push(node);
                }
                None
            }
            Some(Frame::Seq { node: seq, .. }) => {
                seq.push(node);
                None
            }
            Some(Frame::Map { node: map, key, .. }) => match key.take() {
                None => match node.as_str() {
                    Some(k) => {
                        *key = Some(k.to_owned());
                        None
                    }
                    None => Some("mapping and sequence keys are not supported"),
                },
                Some(k) if k == "<<" && node.is_branch() => {
                    merge_key(map, node);
                    None
                }
                Some(k) => {
                    map_insert(map, k, node);
                    None
                }
            },
            Some(Frame::OMapSeq {
                node: om,
                in_item,
                key,
                ..
            }) => {
                if !*in_item {
                    // A bare scalar entry in an omap sequence: a key with a null value.
                    match node.as_str() {
                        Some(k) => {
                            map_insert(om, k.to_owned(), Node::null());
                            None
                        }
                        None => Some("!!omap entries must be single-pair mappings"),
                    }
                } else {
                    match key.take() {
                        None => match node.as_str() {
                            Some(k) => {
                                *key = Some(k.to_owned());
                                None
                            }
                            None => Some("mapping and sequence keys are not supported"),
                        },
                        Some(k) => {
                            map_insert(om, k, node);
                            None
                        }
                    }
                }
            }
        };
        if let Some(e) = err {
            self.fail(e, mark);
        }
    }
}

fn map_insert(map: &mut Node, k: String, v: Node) {
    match &mut map.value {
        Value::Map(m) => {
            m.insert(k, v);
        }
        Value::OMap(m) => {
            m.shift_remove(&k);
            m.insert(k, v);
        }
        _ => unreachable!(),
    }
}

/// `<<: *alias` or `<<: [*a, *b]`: copy keys that are not already present.
fn merge_key(map: &mut Node, src: Node) {
    let sources: Vec<Node> = match src.value {
        Value::Seq(q) => q.into_iter().collect(),
        _ => vec![src],
    };
    for s in sources {
        let entries: Vec<(String, Node)> = match s.value {
            Value::Map(m) => m.into_iter().collect(),
            Value::OMap(m) => m.into_iter().collect(),
            _ => continue,
        };
        for (k, v) in entries {
            if map.get(&k).is_none() {
                map_insert(map, k, v);
            }
        }
    }
}

impl MarkedEventReceiver for Builder {
    fn on_event(&mut self, ev: Event, mark: Marker) {
        if self.error.is_some() {
            return;
        }
        match ev {
            Event::Scalar(v, style, anchor, tag) => {
                let mut node = if style == TScalarStyle::Plain
                    && tag.is_none()
                    && (v == "~" || v.is_empty())
                {
                    Node::null()
                } else {
                    Node::scalar(v)
                };
                node.tag = tag.as_ref().map(tag_display);
                self.finish(node, anchor, mark);
            }
            Event::Alias(id) => match self.anchors.get(&id).cloned() {
                Some(n) => self.add(n, mark),
                None => self.fail("unknown alias", mark),
            },
            Event::SequenceStart(anchor, tag) => {
                let tag = tag.as_ref().map(tag_display);
                match tag.as_deref() {
                    Some("!!omap") | Some("!!pairs") => self.stack.push(Frame::OMapSeq {
                        node: Node::omap(),
                        in_item: false,
                        key: None,
                        anchor,
                    }),
                    Some("!!seq") | None => self.stack.push(Frame::Seq {
                        node: Node::seq(),
                        anchor,
                    }),
                    Some(_) => self.stack.push(Frame::Seq {
                        node: Node::seq().with_tag(tag.unwrap()),
                        anchor,
                    }),
                }
            }
            Event::SequenceEnd => match self.stack.pop() {
                Some(Frame::Seq { node, anchor }) | Some(Frame::OMapSeq { node, anchor, .. }) => {
                    self.finish(node, anchor, mark)
                }
                _ => self.fail("unbalanced sequence", mark),
            },
            Event::MappingStart(anchor, tag) => {
                if let Some(Frame::OMapSeq { in_item, .. }) = self.stack.last_mut() {
                    if !*in_item {
                        *in_item = true;
                        return;
                    }
                }
                let tag = tag.as_ref().map(tag_display);
                let node = match tag.as_deref() {
                    Some("!!omap") => Node::omap(),
                    Some("!!map") | None => Node::map(),
                    Some(_) => Node::map().with_tag(tag.unwrap()),
                };
                self.stack.push(Frame::Map {
                    node,
                    key: None,
                    anchor,
                });
            }
            Event::MappingEnd => {
                if let Some(Frame::OMapSeq { in_item, .. }) = self.stack.last_mut() {
                    if *in_item {
                        *in_item = false;
                        return;
                    }
                }
                match self.stack.pop() {
                    Some(Frame::Map { node, key, anchor }) => {
                        let mut node = node;
                        if let Some(k) = key {
                            // `? key` without a value (e.g. in a !!set)
                            map_insert(&mut node, k, Node::null());
                        }
                        self.finish(node, anchor, mark)
                    }
                    _ => self.fail("unbalanced mapping", mark),
                }
            }
            Event::StreamStart
            | Event::StreamEnd
            | Event::DocumentStart
            | Event::DocumentEnd
            | Event::Nothing => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::{Kind, DELETE_TAG};

    fn one(s: &str) -> Node {
        let mut d = parse_documents(s).unwrap();
        assert_eq!(d.len(), 1, "{s}");
        d.remove(0)
    }

    #[test]
    fn basic() {
        let n = one("a: 1\nb: [x, y]\nc:\n  d: ~\n  e: ''\n");
        assert_eq!(n.at("/a").unwrap().as_str(), Some("1"));
        assert_eq!(n.at("/b").unwrap().len(), 2);
        assert_eq!(n.at("/c/d").unwrap().as_str(), Some(""));
        assert!(n.at("/c/e").unwrap().is_empty());
    }

    #[test]
    fn tags() {
        let n = one("a: !!str 123\nb: !!binary aGVsbG8=\nc: !custom x\nd: !ydb!delete\n");
        assert_eq!(n.at("/a").unwrap().tag(), Some("!!str"));
        assert_eq!(n.at("/b").unwrap().tag(), Some("!!binary"));
        assert_eq!(n.at("/c").unwrap().tag(), Some("!custom"));
        assert_eq!(n.at("/d").unwrap().tag(), Some(DELETE_TAG));
        let n = one("%TAG !ydb! tag:github.com/neoul/libydb/\n---\nx: !ydb!delete\n");
        assert!(n.at("/x").unwrap().is_delete_marker());
    }

    #[test]
    fn omap_and_set() {
        let n = one(
            "o: !!omap\n  - z: 1\n  - a: 2\nf: !!omap [ one: 1, two: 2 ]\ns: !!set\n  ? x\n  ? y\n",
        );
        let o = n.at("/o").unwrap();
        assert_eq!(o.kind(), Kind::OMap);
        assert_eq!(
            o.children().map(|(k, _)| k.to_string()).collect::<Vec<_>>(),
            ["z", "a"]
        );
        assert_eq!(n.at("/f").unwrap().kind(), Kind::OMap);
        let s = n.at("/s").unwrap();
        assert_eq!(s.tag(), Some("!!set"));
        assert_eq!(s.len(), 2);
    }

    #[test]
    fn anchors_and_merge() {
        let n = one("base: &b\n  x: 1\n  y: 2\nderived:\n  <<: *b\n  y: 3\ncopy: *b\n");
        assert_eq!(n.at("/derived/x").unwrap().as_str(), Some("1"));
        assert_eq!(n.at("/derived/y").unwrap().as_str(), Some("3"));
        assert_eq!(n.at("/copy/y").unwrap().as_str(), Some("2"));
    }

    #[test]
    fn a_leading_byte_order_mark_is_removed() {
        // YAML 1.2.2 §5.2: a BOM may start a document; it is not data.
        assert_eq!(
            one("\u{feff}a: 1\n").get("a").and_then(Node::as_str),
            Some("1")
        );
        assert_eq!(
            one("\u{feff}{\"a\": 1}").get("a").and_then(Node::as_str),
            Some("1")
        );
        assert_eq!(parse_documents("\u{feff}").unwrap().len(), 0);
        // Only one is removed; a second one and one inside a value are data.
        assert!(one("\u{feff}\u{feff}a: 1\n").get("\u{feff}a").is_some());
        assert_eq!(
            one("a: x\u{feff}y\n").get("a").and_then(Node::as_str),
            Some("x\u{feff}y")
        );
        // The text after the mark is still checked.
        assert!(parse_documents("\u{feff}a: [1\n").is_err());
    }

    #[test]
    fn ydb_and_yang_tags_work_without_a_directive() {
        let n = one("a: !yang!uint16 5\nb: !ydb!delete\n");
        assert_eq!(n.get("a").unwrap().tag(), Some("!yang!uint16"));
        assert_eq!(n.get("a").and_then(Node::as_str), Some("5"));
        assert!(n.get("b").unwrap().is_delete_marker());
        // In every document, with a name that has `:`.
        let d = parse_documents("a: !yang!list:name\n  - name: x\n---\nb: !yang!boolean true\n")
            .unwrap();
        assert_eq!(d.len(), 2);
        assert_eq!(d[0].get("a").unwrap().tag(), Some("!yang!list:name"));
        assert_eq!(d[1].get("b").unwrap().tag(), Some("!yang!boolean"));
        // A tag and a string that mentions a handle in the same text.
        let n = one("a: !yang!x \"keep !yang!y\"\n");
        assert_eq!(n.get("a").unwrap().tag(), Some("!yang!x"));
        assert_eq!(n.get("a").and_then(Node::as_str), Some("keep !yang!y"));
        // Text before a tag with multi-byte characters.
        let n = one("k: 한글 !yang!no\nb: !yang!x 1\n");
        assert_eq!(n.get("k").and_then(Node::as_str), Some("한글 !yang!no"));
        assert_eq!(n.get("b").unwrap().tag(), Some("!yang!x"));
    }

    #[test]
    fn a_handle_inside_text_is_data() {
        let plain = one("a: see !yang!x here\n");
        assert_eq!(
            plain.get("a").and_then(Node::as_str),
            Some("see !yang!x here")
        );
        assert_eq!(plain.get("a").unwrap().tag(), None);
        let quoted = one("a: \"see !ydb!delete here\"\nb: 'x !yang!y'\n");
        assert_eq!(
            quoted.get("a").and_then(Node::as_str),
            Some("see !ydb!delete here")
        );
        assert_eq!(quoted.get("b").and_then(Node::as_str), Some("x !yang!y"));
        let block = one("a: |\n  use !yang!list:name\n  to declare\n");
        assert_eq!(
            block.get("a").and_then(Node::as_str),
            Some("use !yang!list:name\nto declare\n")
        );
        let key = one("\"!yang!k\": v\n");
        assert_eq!(key.get("!yang!k").and_then(Node::as_str), Some("v"));
        let comment = one("a: 1 # !yang!x\n");
        assert_eq!(comment.get("a").and_then(Node::as_str), Some("1"));
        let flow = one("a: [!yang!x 1, 'q !ydb!y']\n");
        assert_eq!(flow.at("/a/0").unwrap().tag(), Some("!yang!x"));
        assert_eq!(flow.at("/a/1").and_then(Node::as_str), Some("q !ydb!y"));
    }

    #[test]
    fn tag_errors_are_still_reported() {
        // An unknown handle is not rewritten and the parser refuses it.
        assert!(parse_documents("a: !foo!x 1\n").is_err());
        // A syntax error after a tag is reported, not hidden by the rewrite.
        assert!(parse_documents("a: !yang!x [1\n").is_err());
        assert!(parse_documents("a: !yang!x 1\nb: [\n").is_err());
    }

    #[test]
    fn multi_doc_and_errors() {
        assert_eq!(parse_documents("a: 1\n---\nb: 2\n...\n").unwrap().len(), 2);
        assert!(parse_documents("").unwrap().is_empty());
        assert!(parse_documents("a: [1\n").is_err());
        assert!(parse_documents("? [a, b]\n: x\n").is_err());
    }
}
