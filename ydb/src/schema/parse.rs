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
    pub fn subs_of<'a>(&'a self, keyword: &'a str) -> impl Iterator<Item = &'a Stmt> + 'a {
        self.subs.iter().filter(move |s| s.keyword == keyword)
    }
}

struct Lexer<'a> {
    src: &'a [u8],
    text: &'a str,
    i: usize,
    line: usize,
    file: &'a str,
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

    fn unquoted(&mut self) -> String {
        let start = self.i;
        while let Some(c) = self.peek() {
            let comment = c == b'/' && matches!(self.src.get(self.i + 1), Some(b'/' | b'*'));
            if matches!(
                c,
                b' ' | b'\t' | b'\r' | b'\n' | b';' | b'{' | b'}' | b'"' | b'\''
            ) || comment
            {
                break;
            }
            self.bump();
        }
        self.text[start..self.i].to_owned()
    }

    fn double_quoted(&mut self) -> Result<String> {
        let indent = self.column(self.i) + 1;
        self.bump(); // "
        let mut raw = String::new();
        loop {
            let start = self.i;
            let c = self.bump().ok_or_else(|| self.err("unterminated string"))?;
            match c {
                b'"' => break,
                b'\\' => {
                    let e = self.bump().ok_or_else(|| self.err("unterminated string"))?;
                    match e {
                        b'n' => raw.push('\n'),
                        b't' => raw.push('\t'),
                        b'"' => raw.push('"'),
                        b'\\' => raw.push('\\'),
                        other => {
                            raw.push('\\');
                            raw.push(other as char);
                        }
                    }
                }
                _ => {
                    // Copy the whole UTF-8 character.
                    let mut end = start + 1;
                    while end < self.src.len() && !self.text.is_char_boundary(end) {
                        end += 1;
                    }
                    raw.push_str(&self.text[start..end]);
                    while self.i < end {
                        self.bump();
                    }
                }
            }
        }
        Ok(trim_lines(&raw, indent))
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
            _ => Ok(Some(self.unquoted())),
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
            let keyword = self.unquoted();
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
    let mut lx = Lexer {
        src: text.as_bytes(),
        text,
        i: 0,
        line: 1,
        file,
    };
    lx.statements(true)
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
}
