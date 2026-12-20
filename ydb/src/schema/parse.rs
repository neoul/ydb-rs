//! YANG statement syntax (RFC 7950 §6): `keyword [argument] (";" | "{" ... "}")`.
//!
//! This layer knows nothing about statement meanings; it produces a tree of
//! [`Stmt`]s with quoting, escaping, whitespace trimming of multi-line
//! double-quoted strings (§6.1.3), `+` concatenation and comments handled.

use crate::error::{Error, Result};

/// One YANG statement.
#[derive(Clone, Debug, PartialEq)]
pub struct Stmt {
    /// Keyword, e.g. `container` or `ext:annotation` for extensions.
    pub keyword: String,
    /// Argument, if any.
    pub arg: Option<String>,
    /// Sub-statements.
    pub subs: Vec<Stmt>,
    /// 1-based line of the keyword.
    pub line: usize,
}

impl Stmt {
    /// The argument, or "" when absent.
    pub fn arg(&self) -> &str {
        self.arg.as_deref().unwrap_or("")
    }
    /// First sub-statement with `keyword`.
    pub fn sub(&self, keyword: &str) -> Option<&Stmt> {
        self.subs.iter().find(|s| s.keyword == keyword)
    }
    /// Argument of the first sub-statement with `keyword`.
    pub fn sub_arg(&self, keyword: &str) -> Option<&str> {
        self.sub(keyword).map(Stmt::arg)
    }
    /// All sub-statements with `keyword`.
    pub fn subs_with<'a>(&'a self, keyword: &'a str) -> impl Iterator<Item = &'a Stmt> + 'a {
        self.subs.iter().filter(move |s| s.keyword == keyword)
    }
}

struct Lexer<'a> {
    src: &'a [u8],
    text: &'a str,
    i: usize,
    line: usize,
    file: &'a str,
    notes: Vec<LexNote>,
}

impl<'a> Lexer<'a> {
    fn err(&self, msg: &str) -> Error {
        Error::Schema {
            file: self.file.to_owned(),
            line: self.line,
            msg: msg.to_owned(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.i).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let c = self.peek()?;
        self.i += 1;
        if c == b'\n' {
            self.line += 1;
        }
        Some(c)
    }

    /// Skip whitespace and comments.
    fn skip(&mut self) -> Result<()> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => {
                    self.bump();
                }
                Some(b'/') if self.src.get(self.i + 1) == Some(&b'/') => {
                    while !matches!(self.peek(), None | Some(b'\n')) {
                        self.bump();
                    }
                }
                Some(b'/') if self.src.get(self.i + 1) == Some(&b'*') => {
                    self.i += 2;
                    loop {
                        match self.peek() {
                            None => return Err(self.err("unterminated comment")),
                            Some(b'*') if self.src.get(self.i + 1) == Some(&b'/') => {
                                self.i += 2;
                                break;
                            }
                            _ => {
                                self.bump();
                            }
                        }
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    /// Column (0-based, tabs = 8) of byte offset `pos`.
    fn column(&self, pos: usize) -> usize {
        let start = self.text[..pos].rfind('\n').map_or(0, |n| n + 1);
        self.text[start..pos]
            .chars()
            .fold(0, |c, ch| if ch == '\t' { c + 8 - c % 8 } else { c + 1 })
    }

    /// An unquoted string. YANG 1.0 lets an argument contain quote characters,
    /// YANG 1.1 does not; the lexer accepts both and notes the quotes in an
    /// argument (`arg`) so the version check can report them.
    fn unquoted(&mut self, arg: bool) -> String {
        let start = self.i;
        while let Some(c) = self.peek() {
            let comment = c == b'/' && matches!(self.src.get(self.i + 1), Some(b'/' | b'*'));
            let quote = matches!(c, b'"' | b'\'');
            if matches!(c, b' ' | b'\t' | b'\r' | b'\n' | b';' | b'{' | b'}')
                || (quote && !arg)
                || comment
            {
                break;
            }
            self.bump();
        }
        let s = &self.text[start..self.i];
        if arg && s.contains(['"', '\'']) {
            self.notes.push(LexNote {
                line: self.line,
                kind: NoteKind::QuoteInUnquoted,
            });
        }
        s.to_owned()
    }

    /// A double-quoted string. RFC 7950 §6.1.3: whitespace is trimmed first and
    /// backslash escapes are substituted afterwards. An escape other than `\n`,
    /// `\t`, `\"` and `\\` is illegal in YANG 1.1; it is noted and kept as written.
    fn double_quoted(&mut self) -> Result<String> {
        let indent = self.column(self.i) + 1;
        self.bump(); // "
        let start = self.i;
        loop {
            match self.bump().ok_or_else(|| self.err("unterminated string"))? {
                b'"' => break,
                b'\\' => {
                    let line = self.line;
                    let at = self.i;
                    let e = self.bump().ok_or_else(|| self.err("unterminated string"))?;
                    if !matches!(e, b'n' | b't' | b'"' | b'\\') {
                        let ch = self.text[at..].chars().next().unwrap_or('?');
                        self.notes.push(LexNote {
                            line,
                            kind: NoteKind::BadEscape(ch),
                        });
                    }
                }
                _ => {}
            }
        }
        let raw = &self.text[start..self.i - 1];
        Ok(unescape(&trim_lines(raw, indent)))
    }

    fn single_quoted(&mut self) -> Result<String> {
        self.bump(); // '
        let start = self.i;
        loop {
            match self.bump() {
                None => return Err(self.err("unterminated string")),
                Some(b'\'') => return Ok(self.text[start..self.i - 1].to_owned()),
                _ => {}
            }
        }
    }

    /// An argument: an unquoted string or quoted strings joined with `+`.
    fn argument(&mut self) -> Result<Option<String>> {
        match self.peek() {
            Some(b'"' | b'\'') => {
                let mut s = self.quoted()?;
                loop {
                    let save = (self.i, self.line);
                    self.skip()?;
                    if self.peek() == Some(b'+') {
                        self.bump();
                        self.skip()?;
                        if !matches!(self.peek(), Some(b'"' | b'\'')) {
                            return Err(self.err("expected a quoted string after `+`"));
                        }
                        s.push_str(&self.quoted()?);
                    } else {
                        (self.i, self.line) = save;
                        return Ok(Some(s));
                    }
                }
            }
            Some(b';' | b'{') => Ok(None),
            None => Err(self.err("unexpected end of input")),
            _ => Ok(Some(self.unquoted(true))),
        }
    }

    fn quoted(&mut self) -> Result<String> {
        if self.peek() == Some(b'"') {
            self.double_quoted()
        } else {
            self.single_quoted()
        }
    }

    fn statements(&mut self, top: bool) -> Result<Vec<Stmt>> {
        let mut out = Vec::new();
        loop {
            self.skip()?;
            match self.peek() {
                None if top => return Ok(out),
                None => return Err(self.err("missing `}`")),
                Some(b'}') if !top => {
                    self.bump();
                    return Ok(out);
                }
                Some(b'}') => return Err(self.err("unexpected `}`")),
                _ => {}
            }
            let line = self.line;
            let keyword = self.unquoted(false);
            if keyword.is_empty() {
                return Err(self.err("expected a keyword"));
            }
            self.skip()?;
            let arg = self.argument()?;
            self.skip()?;
            let subs = match self.bump() {
                Some(b';') => Vec::new(),
                Some(b'{') => self.statements(false)?,
                _ => return Err(self.err(&format!("expected `;` or `{{` after `{keyword}`"))),
            };
            out.push(Stmt {
                keyword,
                arg,
                subs,
                line,
            });
        }
    }
}

/// RFC 7950 §6.1.3: drop trailing whitespace before each line break and the
/// indentation of continuation lines up to the column after the opening quote.
fn trim_lines(raw: &str, indent: usize) -> String {
    if !raw.contains('\n') {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    for (n, line) in raw.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let mut l = line;
        if n > 0 {
            let mut col = 0;
            let mut cut = 0;
            for (i, ch) in l.char_indices() {
                if col >= indent || !(ch == ' ' || ch == '\t') {
                    break;
                }
                col = if ch == '\t' {
                    col + 8 - col % 8
                } else {
                    col + 1
                };
                cut = i + ch.len_utf8();
            }
            l = &l[cut..];
        }
        let is_last = n == raw.matches('\n').count();
        out.push_str(if is_last {
            l
        } else {
            l.trim_end_matches([' ', '\t'])
        });
    }
    out
}

/// Parse a `.yang` file's text into its top-level statements.
pub fn parse(text: &str, file: &str) -> Result<Vec<Stmt>> {
    parse_with_notes(text, file).map(|(stmts, _)| stmts)
}

/// Parse, and also return what the lexer saw that depends on the YANG version.
pub(crate) fn parse_with_notes(text: &str, file: &str) -> Result<(Vec<Stmt>, Vec<LexNote>)> {
    let mut lx = Lexer {
        src: text.as_bytes(),
        text,
        i: 0,
        line: 1,
        file,
        notes: Vec::new(),
    };
    let stmts = lx.statements(true)?;
    let mut notes = lx.notes;
    let mut line = 1;
    for ch in text.chars() {
        match ch {
            '\n' => line += 1,
            '\t' | '\r' => {}
            c if (c as u32) < 0x20 || is_noncharacter(c) => notes.push(LexNote {
                line,
                kind: NoteKind::IllegalChar(c as u32),
            }),
            _ => {}
        }
    }
    notes.sort_by_key(|n| n.line);
    Ok((stmts, notes))
}

/// Something the lexer accepted that is legal in YANG 1.0 but not in 1.1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LexNote {
    pub line: usize,
    pub kind: NoteKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NoteKind {
    /// A backslash followed by this character in a double-quoted string.
    BadEscape(char),
    /// A quote character inside an unquoted argument.
    QuoteInUnquoted,
    /// A C0 control character (other than tab, CR, LF) or a noncharacter.
    IllegalChar(u32),
}

/// Unicode noncharacters: U+FDD0..U+FDEF and the last two code points of each plane.
pub(crate) fn is_noncharacter(c: char) -> bool {
    let c = c as u32;
    (0xFDD0..=0xFDEF).contains(&c) || (c & 0xFFFE) == 0xFFFE
}

/// Substitute the escapes of a double-quoted string. An unknown escape is kept as written.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('"') => out.push('"'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statements_and_strings() {
        let src = r#"
module m { // comment
  namespace "urn:m"; prefix m;
  /* block
     comment */
  leaf x { type string { pattern '[a-z]+' + "\d*"; } description
    "line one
     line two\t\"q\"";
  }
  ext:anno x;
}"#;
        let s = parse(src, "m.yang").unwrap();
        assert_eq!(s.len(), 1);
        let m = &s[0];
        assert_eq!((m.keyword.as_str(), m.arg()), ("module", "m"));
        assert_eq!(m.sub_arg("namespace"), Some("urn:m"));
        let leaf = m.sub("leaf").unwrap();
        assert_eq!(
            leaf.sub("type").unwrap().sub_arg("pattern"),
            Some("[a-z]+\\d*")
        );
        assert_eq!(
            leaf.sub_arg("description"),
            Some("line one\nline two\t\"q\"")
        );
        assert_eq!(m.sub("ext:anno").unwrap().line, 10);
        assert!(parse("module m { leaf x { }", "x").is_err());
        assert!(parse("module m { leaf x \"y }", "x").is_err());
    }

    fn notes(src: &str) -> Vec<(usize, NoteKind)> {
        parse_with_notes(src, "t.yang")
            .unwrap()
            .1
            .into_iter()
            .map(|n| (n.line, n.kind))
            .collect()
    }

    #[test]
    fn escape_is_substituted_after_whitespace_is_trimmed() {
        // One line: the escaped newline is not a line break of the file, so the
        // spaces after it are data, not indentation.
        let s = parse(r#"a "x\n  y";"#, "t.yang").unwrap();
        assert_eq!(s[0].arg(), "x\n  y");
    }

    #[test]
    fn real_line_breaks_are_still_trimmed() {
        // The opening quote is in column 3, so three of the six spaces are indentation;
        // the spaces before the line break are dropped.
        let s = parse("a \"x   \n      y\";", "t.yang").unwrap();
        assert_eq!(s[0].arg(), "x\n   y");
    }

    #[test]
    fn legal_escapes_leave_no_note() {
        assert_eq!(notes(r#"a "\n \t \" \\";"#), []);
    }

    #[test]
    fn illegal_escape_is_noted_with_its_line_and_kept() {
        let src = "a;\nb \"ok\n  \\d\";";
        assert_eq!(notes(src), [(3, NoteKind::BadEscape('d'))]);
        assert_eq!(parse(src, "t.yang").unwrap()[1].arg(), "ok\n\\d");
    }

    #[test]
    fn quote_inside_an_unquoted_argument_is_accepted_and_noted() {
        let s = parse("a b\"c;", "t.yang").unwrap();
        assert_eq!(s[0].arg(), "b\"c");
        assert_eq!(notes("a b\"c;"), [(1, NoteKind::QuoteInUnquoted)]);
        assert_eq!(notes("a b'c;"), [(1, NoteKind::QuoteInUnquoted)]);
    }

    #[test]
    fn a_quoted_argument_leaves_no_quote_note() {
        assert_eq!(notes("a \"b\" + 'c';"), []);
    }

    #[test]
    fn unterminated_string_is_still_an_error() {
        assert!(parse("a \"never closed;", "t.yang").is_err());
    }

    #[test]
    fn control_characters_and_noncharacters_are_noted() {
        assert_eq!(notes("a;\n// \u{1}\nb;"), [(2, NoteKind::IllegalChar(1))]);
        assert_eq!(
            notes("a \"\u{FFFE}\";"),
            [(1, NoteKind::IllegalChar(0xFFFE))]
        );
        assert_eq!(
            notes("a \"\u{FDD0}\";"),
            [(1, NoteKind::IllegalChar(0xFDD0))]
        );
        assert_eq!(
            notes("a \"\u{10FFFF}\";"),
            [(1, NoteKind::IllegalChar(0x10FFFF))]
        );
    }

    #[test]
    fn tab_cr_lf_and_ordinary_unicode_are_legal() {
        assert_eq!(notes("a\t\"é한\u{1F600}\";\r\n"), []);
    }

    #[test]
    fn noncharacter_predicate_covers_the_ranges() {
        for c in [
            '\u{FDD0}',
            '\u{FDEF}',
            '\u{FFFE}',
            '\u{FFFF}',
            '\u{1FFFE}',
            '\u{10FFFF}',
        ] {
            assert!(is_noncharacter(c), "{c:?}");
        }
        for c in ['a', '\u{FDCF}', '\u{FDF0}', '\u{FFFD}', '\u{10000}'] {
            assert!(!is_noncharacter(c), "{c:?}");
        }
    }
}
