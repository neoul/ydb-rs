//! Paths and path expressions.
//!
//! Two syntaxes are accepted wherever a path is expected:
//!
//! * **Slash paths** (libydb style): `/system/fan/0/speed`. `\/`, `\=` and `\\`
//!   escape the special characters. `+` as the last segment appends to a
//!   sequence. A numeric segment addresses a sequence entry when the parent is a
//!   sequence and is a plain key otherwise.
//! * **yq-style expressions**: `.system.fan[0].speed`, `."key.with.dots"`,
//!   `.list[-1]`, `.list[]` / `.*` (every child), `..` (recursive descent),
//!   `.list[+]` (append a new entry, write only; may be followed by more steps) and filters such as
//!   `.interfaces[] | select(.name == "eth0")` (`==` and `!=`).
//! * **Key predicates** (YANG lists, gNMI/XPath style) in both syntaxes:
//!   `.interfaces.interface[name=eth0].mtu`,
//!   `/interfaces/interface[name=eth0]/mtu`, several keys as
//!   `[name=a][type=b]` or `[name=a,type=b]`, quoted values
//!   (`[name="eth 0/1"]`), wildcards (`[name=*]`) and leaf-list values
//!   (`.dns[.=8.8.8.8]`). On a keyed `!ydb!list` the lookup is direct; on a
//!   plain sequence the predicate filters entries by their fields.
//!
//! A concrete [`Path`] (a list of [`Seg`]s) is what the data tree reports
//! back, for example in [`Change`](crate::Change). It is displayed in yq form
//! (`.a.b[0]`) and can be converted to slash form with [`Path::to_slash`].

use std::borrow::Cow;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// One segment of a concrete path.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Seg {
    /// Position in a sequence.
    Index(usize),
    /// Key in a mapping.
    Key(String),
    /// Entry of a YANG list, by key name and value (`[name=eth0]`), in the
    /// order of the list's `key` statement.
    Keys(Vec<(String, String)>),
}

impl Seg {
    /// The segment as a mapping key (an index is rendered as its decimal string).
    pub fn as_key(&self) -> Cow<'_, str> {
        match self {
            Seg::Key(k) => Cow::Borrowed(k),
            Seg::Index(i) => Cow::Owned(i.to_string()),
            Seg::Keys(kv) => Cow::Owned(crate::yang::entry_key(kv.iter().map(|(_, v)| v.as_str()))),
        }
    }

    /// The segment as a sequence index, if it is one or parses as one.
    pub fn as_index(&self) -> Option<usize> {
        match self {
            Seg::Index(i) => Some(*i),
            Seg::Key(k) => k.parse().ok(),
            Seg::Keys(_) => None,
        }
    }
}

impl fmt::Display for Seg {
    /// yq form of one segment: `.key`, `[0]` or `[name=eth0]`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&Path(vec![self.clone()]), f)
    }
}

impl From<&str> for Seg {
    fn from(s: &str) -> Self {
        Seg::Key(s.to_owned())
    }
}

impl From<String> for Seg {
    fn from(s: String) -> Self {
        Seg::Key(s)
    }
}

impl From<usize> for Seg {
    fn from(i: usize) -> Self {
        Seg::Index(i)
    }
}

/// A concrete location in the data tree.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Path(pub(crate) Vec<Seg>);

impl Path {
    /// The root path (`.` or `/`).
    pub fn root() -> Self {
        Path(Vec::new())
    }

    /// Build a path from segments.
    pub fn from_segments(segs: impl IntoIterator<Item = Seg>) -> Self {
        Path(segs.into_iter().collect())
    }

    /// The segments of this path.
    pub fn segments(&self) -> &[Seg] {
        &self.0
    }

    /// Number of segments.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// True for the root path.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The last segment, if any.
    pub fn last(&self) -> Option<&Seg> {
        self.0.last()
    }

    /// The parent path (the root is its own parent).
    pub fn parent(&self) -> Path {
        let mut v = self.0.clone();
        v.pop();
        Path(v)
    }

    /// Append a segment.
    pub fn push(&mut self, seg: impl Into<Seg>) {
        self.0.push(seg.into());
    }

    /// Remove the last segment.
    pub fn pop(&mut self) -> Option<Seg> {
        self.0.pop()
    }

    /// A new path with `seg` appended.
    pub fn join(&self, seg: impl Into<Seg>) -> Path {
        let mut p = self.clone();
        p.push(seg);
        p
    }

    /// True if `prefix` is this path or one of its ancestors.
    ///
    /// `Seg::Index(3)` and `Seg::Key("3")` compare equal here, so a hook
    /// registered with a slash path (`/list/3`) matches index segments.
    pub fn starts_with(&self, prefix: &Path) -> bool {
        prefix.0.len() <= self.0.len() && prefix.0.iter().zip(&self.0).all(|(a, b)| seg_eq(a, b))
    }

    /// Render as a libydb-style slash path (`/a/b/0`).
    pub fn to_slash(&self) -> String {
        if self.0.is_empty() {
            return "/".into();
        }
        let mut out = String::new();
        for seg in &self.0 {
            out.push('/');
            match seg {
                Seg::Index(i) => out.push_str(&i.to_string()),
                Seg::Key(k) => {
                    // without the escape, the whole name is an operator
                    if matches!(k.as_str(), "*" | "**" | "+") {
                        out.push('\\');
                    }
                    for c in k.chars() {
                        if matches!(c, '/' | '\\' | '=' | '[') {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                }
                Seg::Keys(kv) => {
                    // The list name is the previous segment: `/interface[name=eth0]`.
                    if out.ends_with('/') {
                        out.pop();
                    }
                    write_predicates(&mut out, kv);
                }
            }
        }
        out
    }

    /// Parse a concrete path. Wildcards, recursion, filters and negative
    /// indexes are rejected; use [`Expr`] for those.
    pub fn parse(s: &str) -> Result<Path> {
        let expr = Expr::parse(s)?;
        let mut segs = Vec::with_capacity(expr.steps.len());
        for step in expr.steps {
            segs.push(match step {
                Step::Key(k) => Seg::Key(k),
                Step::Index(i) if i >= 0 => Seg::Index(i as usize),
                Step::Keys(kv) if kv.iter().all(|(_, v)| v.is_some()) => {
                    Seg::Keys(kv.into_iter().map(|(k, v)| (k, v.unwrap())).collect())
                }
                _ => {
                    return Err(Error::InvalidPath(format!(
                        "{s}: not a concrete path (wildcard, filter, append or negative index)"
                    )))
                }
            });
        }
        Ok(Path(segs))
    }
}

fn seg_eq(a: &Seg, b: &Seg) -> bool {
    match (a, b) {
        (Seg::Index(x), Seg::Index(y)) => x == y,
        (Seg::Key(x), Seg::Key(y)) => x == y,
        (Seg::Index(i), Seg::Key(k)) | (Seg::Key(k), Seg::Index(i)) => {
            k.parse::<usize>().ok() == Some(*i)
        }
        (Seg::Keys(x), Seg::Keys(y)) => x.len() == y.len() && x.iter().all(|p| y.contains(p)),
        (Seg::Keys(kv), Seg::Key(k)) | (Seg::Key(k), Seg::Keys(kv)) => {
            *k == crate::yang::entry_key(kv.iter().map(|(_, v)| v.as_str()))
        }
        (Seg::Keys(_), Seg::Index(_)) | (Seg::Index(_), Seg::Keys(_)) => false,
    }
}

/// True if `k` can be written as `.k` in yq syntax without quoting.
pub(crate) fn is_plain_key(k: &str) -> bool {
    let mut chars = k.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || c == '_' || c == '-' || c == ':')
}

/// Value in a predicate, quoted when it would not survive bare.
fn pred_value(v: &str) -> String {
    let bare = !v.is_empty()
        && v != "*"
        && !v.chars().any(|c| {
            c.is_whitespace()
                || c.is_control()
                || matches!(c, ']' | '[' | '"' | '\'' | ',' | '=' | '\\')
        });
    if bare {
        v.to_owned()
    } else {
        quote(v)
    }
}

fn write_predicates(out: &mut String, kv: &[(String, String)]) {
    for (k, v) in kv {
        out.push('[');
        out.push_str(k);
        out.push('=');
        out.push_str(&pred_value(v));
        out.push(']');
    }
}

impl fmt::Display for Path {
    /// yq form: `.system.fan[0]."key with space"`; the root is `.`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.is_empty() {
            return f.write_str(".");
        }
        for seg in &self.0 {
            match seg {
                Seg::Index(i) => write!(f, "[{i}]")?,
                Seg::Key(k) if is_plain_key(k) => write!(f, ".{k}")?,
                Seg::Key(k) => write!(f, ".{}", quote(k))?,
                Seg::Keys(kv) => {
                    let mut s = String::new();
                    write_predicates(&mut s, kv);
                    f.write_str(&s)?
                }
            }
        }
        Ok(())
    }
}

impl FromStr for Path {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Path::parse(s)
    }
}

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

// ---------------------------------------------------------------------------
// Expressions
// ---------------------------------------------------------------------------

/// One step of a path expression.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Step {
    /// `.key`, `."key"`, `["key"]` or a slash segment.
    Key(String),
    /// `[n]`; negative counts from the end.
    Index(i64),
    /// `[]`, `[*]` or `.*`: every child.
    Any,
    /// `..`: the node itself and every descendant.
    Recurse,
    /// `[+]` or `/+`: a new entry at the end of a sequence (write only).
    Append,
    /// `| select(cond)`.
    Select(Cond),
    /// `[k=v]...`: list entries by key (`None` value = `*`, any value);
    /// `[.=v]` matches a leaf-list value.
    Keys(Vec<(String, Option<String>)>),
}

/// A `select(...)` condition: `path == "value"` or `path != "value"`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cond {
    pub path: Vec<Step>,
    pub negate: bool,
    pub value: String,
}

/// A parsed path expression (slash or yq syntax).
#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub(crate) steps: Vec<Step>,
}

impl Expr {
    /// Parse a slash path or a yq-style expression.
    pub fn parse(s: &str) -> Result<Expr> {
        let t = s.trim();
        if t.is_empty() || t == "/" || t == "." {
            return Ok(Expr { steps: Vec::new() });
        }
        if t.starts_with('.') || t.starts_with('[') {
            let mut p = Parser::new(t);
            let steps = p.steps(false)?;
            p.ws();
            if !p.eof() {
                return Err(p.err("unexpected input"));
            }
            Ok(Expr { steps })
        } else {
            Ok(Expr {
                steps: parse_slash(t)?,
            })
        }
    }

    /// True if the expression names exactly one location (no wildcard,
    /// recursion or filter). Such expressions can create missing nodes.
    pub fn is_concrete(&self) -> bool {
        self.steps.iter().all(|s| match s {
            Step::Key(_) | Step::Index(_) | Step::Append => true,
            Step::Keys(kv) => kv.iter().all(|(_, v)| v.is_some()),
            _ => false,
        })
    }

    /// The longest leading part that is a plain path (keys and non-negative
    /// indexes), e.g. `.a.b` for `.a.b[].c`.
    pub fn concrete_prefix(&self) -> Path {
        let mut segs = Vec::new();
        for s in &self.steps {
            match s {
                Step::Key(k) => segs.push(Seg::Key(k.clone())),
                Step::Index(i) if *i >= 0 => segs.push(Seg::Index(*i as usize)),
                Step::Keys(kv) if kv.iter().all(|(k, v)| v.is_some() && k != ".") => {
                    segs.push(Seg::Keys(
                        kv.iter()
                            .map(|(k, v)| (k.clone(), v.clone().unwrap()))
                            .collect(),
                    ))
                }
                _ => break,
            }
        }
        Path(segs)
    }
}

impl FromStr for Expr {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Expr::parse(s)
    }
}

impl From<&Path> for Expr {
    fn from(p: &Path) -> Self {
        Expr {
            steps: p
                .0
                .iter()
                .map(|s| match s {
                    Seg::Key(k) => Step::Key(k.clone()),
                    Seg::Index(i) => Step::Index(*i as i64),
                    Seg::Keys(kv) => Step::Keys(
                        kv.iter()
                            .map(|(k, v)| (k.clone(), Some(v.clone())))
                            .collect(),
                    ),
                })
                .collect(),
        }
    }
}

fn parse_slash(s: &str) -> Result<Vec<Step>> {
    fn flush(
        cur: &mut String,
        raw: &mut bool,
        preds: &mut String,
        steps: &mut Vec<Step>,
    ) -> Result<()> {
        if !cur.is_empty() {
            let seg = std::mem::take(cur);
            steps.push(match (seg.as_str(), *raw) {
                ("+", true) => Step::Append,
                ("*", true) => Step::Any,
                ("**", true) => Step::Recurse,
                _ => Step::Key(seg),
            });
        }
        *raw = true;
        if !preds.is_empty() {
            let mut p = Parser::new(preds);
            steps.extend(p.steps(false)?);
            preds.clear();
        }
        Ok(())
    }
    let mut steps = Vec::new();
    let mut cur = String::new();
    let mut preds = String::new();
    let (mut escaped, mut raw) = (false, true);
    let (mut in_bracket, mut quote, mut q_esc) = (false, None::<char>, false);
    for c in s.chars() {
        if in_bracket {
            preds.push(c);
            match quote {
                Some(q) => {
                    if q_esc {
                        q_esc = false;
                    } else if c == '\\' && q == '"' {
                        q_esc = true;
                    } else if c == q {
                        quote = None;
                    }
                }
                None if c == '"' || c == '\'' => quote = Some(c),
                None if c == ']' => in_bracket = false,
                None => {}
            }
        } else if escaped {
            cur.push(c);
            escaped = false;
            raw = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '[' {
            in_bracket = true;
            preds.push(c);
        } else if c == '/' {
            flush(&mut cur, &mut raw, &mut preds, &mut steps)?;
        } else if !preds.is_empty() {
            return Err(Error::InvalidPath(format!(
                "{s}: unexpected `{c}` after `]`"
            )));
        } else {
            cur.push(c);
        }
    }
    if in_bracket {
        return Err(Error::InvalidPath(format!("{s}: unterminated `[`")));
    }
    if escaped {
        cur.push('\\');
    }
    flush(&mut cur, &mut raw, &mut preds, &mut steps)?;
    Ok(steps)
}

/// Split `path=value` (slash) or `.path = value` (yq) into the path
/// expression and the value. Returns `None` for the value when there is no
/// assignment.
pub fn parse_assignment(s: &str) -> Result<(Expr, Option<String>)> {
    parse_assignment_ext(s).map(|(e, v, _)| (e, v))
}

/// Like [`parse_assignment`]; the flag is true when the value is an unquoted
/// yq-style flow collection (`{...}` or `[...]`) that should be read as YAML.
pub(crate) fn parse_assignment_ext(s: &str) -> Result<(Expr, Option<String>, bool)> {
    let t = s.trim_start();
    if t.starts_with('.') || t.starts_with('[') {
        let chars: Vec<char> = t.chars().collect();
        let (mut depth, mut in_q, mut esc) = (0i32, false, false);
        for i in 0..chars.len() {
            let c = chars[i];
            if in_q {
                if esc {
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    in_q = false;
                }
                continue;
            }
            match c {
                '"' => in_q = true,
                '[' | '(' => depth += 1,
                ']' | ')' => depth -= 1,
                '=' if depth == 0 => {
                    let prev = if i > 0 { chars[i - 1] } else { ' ' };
                    let next = chars.get(i + 1).copied().unwrap_or(' ');
                    if prev != '=' && prev != '!' && next != '=' {
                        let lhs: String = chars[..i].iter().collect();
                        let rhs: String = chars[i + 1..].iter().collect();
                        let rhs = rhs.trim();
                        let structured = rhs.starts_with('{') || rhs.starts_with('[');
                        return Ok((Expr::parse(&lhs)?, Some(parse_value(rhs)?), structured));
                    }
                }
                _ => {}
            }
        }
        Ok((Expr::parse(t)?, None, false))
    } else {
        let (mut escaped, mut depth, mut quote) = (false, 0i32, None::<char>);
        for (i, c) in t.char_indices() {
            if let Some(q) = quote {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            } else if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if depth > 0 && (c == '"' || c == '\'') {
                quote = Some(c);
            } else if c == '[' {
                depth += 1;
            } else if c == ']' {
                depth -= 1;
            } else if c == '=' && depth == 0 {
                let value = t[i + 1..].trim_end_matches(['\n', '\r']).to_owned();
                return Ok((Expr::parse(&t[..i])?, Some(value), false));
            }
        }
        Ok((Expr::parse(t.trim_end_matches(['\n', '\r']))?, None, false))
    }
}

/// Value on the right of a yq assignment: `"quoted"`, `'quoted'` or bare.
fn parse_value(v: &str) -> Result<String> {
    if v.starts_with('"') {
        let mut p = Parser::new(v);
        let s = p.quoted()?;
        p.ws();
        if !p.eof() {
            return Err(p.err("unexpected input after quoted value"));
        }
        Ok(s)
    } else if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        Ok(v[1..v.len() - 1].replace("''", "'"))
    } else {
        Ok(v.to_owned())
    }
}

struct Parser {
    c: Vec<char>,
    i: usize,
    src: String,
}

impl Parser {
    fn new(s: &str) -> Self {
        Parser {
            c: s.chars().collect(),
            i: 0,
            src: s.to_owned(),
        }
    }
    fn eof(&self) -> bool {
        self.i >= self.c.len()
    }
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }
    fn peek_at(&self, n: usize) -> Option<char> {
        self.c.get(self.i + n).copied()
    }
    fn ws(&mut self) {
        while matches!(self.peek(), Some(c) if c.is_whitespace()) {
            self.i += 1;
        }
    }
    fn err(&self, msg: &str) -> Error {
        Error::InvalidPath(format!("{} (at offset {} in `{}`)", msg, self.i, self.src))
    }
    fn expect(&mut self, ch: char) -> Result<()> {
        self.ws();
        if self.peek() == Some(ch) {
            self.i += 1;
            Ok(())
        } else {
            Err(self.err(&format!("expected `{ch}`")))
        }
    }
    fn word(&mut self, w: &str) -> bool {
        let n = w.chars().count();
        if self.c.len() >= self.i + n && self.c[self.i..self.i + n].iter().copied().eq(w.chars()) {
            self.i += n;
            true
        } else {
            false
        }
    }
    fn ident(&mut self) -> String {
        let start = self.i;
        while matches!(self.peek(), Some(c) if c.is_alphanumeric() || c == '_' || c == '-' || c == ':')
        {
            self.i += 1;
        }
        self.c[start..self.i].iter().collect()
    }

    /// `'single quoted'` (XPath style; `''` is a quote).
    fn squoted(&mut self) -> Result<String> {
        self.expect('\'')?;
        let mut out = String::new();
        loop {
            let c = self.peek().ok_or_else(|| self.err("unterminated string"))?;
            self.i += 1;
            if c == '\'' {
                if self.peek() == Some('\'') {
                    self.i += 1;
                    out.push('\'');
                } else {
                    return Ok(out);
                }
            } else {
                out.push(c);
            }
        }
    }

    /// The inside of `[k=v, k2=v2]` (the `[` is already consumed; the `]` is
    /// consumed here). A bare `*` value is a wildcard (`None`).
    fn predicates(&mut self) -> Result<Vec<(String, Option<String>)>> {
        let mut out = Vec::new();
        loop {
            self.ws();
            let name = if self.peek() == Some('.') {
                self.i += 1;
                ".".to_owned()
            } else {
                let mut id = self.ident();
                if id.is_empty() {
                    return Err(self.err("expected a key name"));
                }
                // a YANG identifier can have a `.` after its first character (RFC 7950 §14)
                while self.peek() == Some('.') {
                    self.i += 1;
                    id.push('.');
                    id.push_str(&self.ident());
                }
                id
            };
            self.expect('=')?;
            self.ws();
            let value = match self.peek() {
                Some('"') => Some(self.quoted()?),
                Some('\'') => Some(self.squoted()?),
                _ => {
                    let start = self.i;
                    while matches!(self.peek(), Some(c) if c != ']' && c != ',') {
                        self.i += 1;
                    }
                    let v: String = self.c[start..self.i]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_owned();
                    if v == "*" {
                        None
                    } else {
                        Some(v)
                    }
                }
            };
            out.push((name, value));
            self.ws();
            match self.peek() {
                Some(',') => self.i += 1,
                Some(']') => {
                    self.i += 1;
                    return Ok(out);
                }
                _ => return Err(self.err("expected `,` or `]` in key predicate")),
            }
        }
    }
    fn quoted(&mut self) -> Result<String> {
        self.expect('"')?;
        let mut out = String::new();
        loop {
            let c = self.peek().ok_or_else(|| self.err("unterminated string"))?;
            self.i += 1;
            match c {
                '"' => return Ok(out),
                '\\' => {
                    let e = self.peek().ok_or_else(|| self.err("unterminated escape"))?;
                    self.i += 1;
                    match e {
                        'n' => out.push('\n'),
                        't' => out.push('\t'),
                        'r' => out.push('\r'),
                        '0' => out.push('\0'),
                        'u' => {
                            let hex: String = self
                                .c
                                .get(self.i..self.i + 4)
                                .unwrap_or(&[])
                                .iter()
                                .collect();
                            let cp = u32::from_str_radix(&hex, 16)
                                .map_err(|_| self.err("bad \\u escape"))?;
                            out.push(char::from_u32(cp).ok_or_else(|| self.err("bad \\u escape"))?);
                            self.i += 4;
                        }
                        other => out.push(other),
                    }
                }
                c => out.push(c),
            }
        }
    }
    fn int(&mut self) -> Result<i64> {
        let start = self.i;
        if self.peek() == Some('-') {
            self.i += 1;
        }
        while matches!(self.peek(), Some(c) if c.is_ascii_digit()) {
            self.i += 1;
        }
        let s: String = self.c[start..self.i].iter().collect();
        s.parse().map_err(|_| self.err("expected an index"))
    }

    fn steps(&mut self, in_cond: bool) -> Result<Vec<Step>> {
        let mut steps = Vec::new();
        loop {
            self.ws();
            let Some(c) = self.peek() else { break };
            match c {
                '.' if self.peek_at(1) == Some('.') => {
                    self.i += 2;
                    steps.push(Step::Recurse);
                    if matches!(self.peek(), Some(c) if c.is_alphabetic() || c == '_' || c == '"') {
                        self.key_after_dot(&mut steps)?;
                    }
                }
                '.' => {
                    self.i += 1;
                    match self.peek() {
                        None => break,
                        Some('[') => continue,
                        Some(c)
                            if c.is_whitespace()
                                || c == '|'
                                || c == ')'
                                || c == '='
                                || c == '!' =>
                        {
                            continue
                        }
                        _ => self.key_after_dot(&mut steps)?,
                    }
                }
                '[' => {
                    self.i += 1;
                    self.ws();
                    let step = match self.peek() {
                        Some(']') => Step::Any,
                        Some('*') => {
                            self.i += 1;
                            Step::Any
                        }
                        Some('+') => {
                            self.i += 1;
                            Step::Append
                        }
                        Some('"') => Step::Key(self.quoted()?),
                        Some(c) if c == '-' || c.is_ascii_digit() => Step::Index(self.int()?),
                        Some(c) if c.is_alphabetic() || c == '_' || c == '.' => {
                            let preds = self.predicates()?;
                            // `[a=1][b=2]` is one step with two keys.
                            match steps.last_mut() {
                                Some(Step::Keys(kv)) => kv.extend(preds),
                                _ => steps.push(Step::Keys(preds)),
                            }
                            continue;
                        }
                        _ => return Err(self.err("expected index, \"key\", key=value, *, + or ]")),
                    };
                    self.expect(']')?;
                    steps.push(step);
                }
                '|' if !in_cond => {
                    self.i += 1;
                    self.ws();
                    if matches!(self.peek(), Some('.') | Some('[')) {
                        continue; // `a | .b` is the same as `a.b`
                    }
                    if !self.word("select") {
                        return Err(self.err("only a path or `select(...)` may follow `|`"));
                    }
                    self.expect('(')?;
                    let cond = self.cond()?;
                    self.expect(')')?;
                    steps.push(Step::Select(cond));
                }
                's' if !in_cond
                    && self.c[self.i..].starts_with(&['s', 'e', 'l', 'e', 'c', 't']) =>
                {
                    self.i += 6;
                    self.expect('(')?;
                    let cond = self.cond()?;
                    self.expect(')')?;
                    steps.push(Step::Select(cond));
                }
                ')' | '=' | '!' if in_cond => break,
                _ => return Err(self.err("unexpected character")),
            }
        }
        Ok(steps)
    }

    fn key_after_dot(&mut self, steps: &mut Vec<Step>) -> Result<()> {
        match self.peek() {
            Some('"') => steps.push(Step::Key(self.quoted()?)),
            Some('*') => {
                self.i += 1;
                steps.push(Step::Any);
            }
            Some(c) if c.is_alphanumeric() || c == '_' => {
                let id = self.ident();
                steps.push(Step::Key(id));
            }
            _ => return Err(self.err("expected a key after `.`")),
        }
        Ok(())
    }

    fn cond(&mut self) -> Result<Cond> {
        self.ws();
        let path = self.steps(true)?;
        self.ws();
        let negate = if self.word("==") {
            false
        } else if self.word("!=") {
            true
        } else {
            return Err(self.err("expected `==` or `!=`"));
        };
        self.ws();
        let value = if self.peek() == Some('"') {
            self.quoted()?
        } else {
            let start = self.i;
            while matches!(self.peek(), Some(c) if c != ')' && !c.is_whitespace()) {
                self.i += 1;
            }
            self.c[start..self.i].iter().collect()
        };
        Ok(Cond {
            path,
            negate,
            value,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(s: &str) -> Vec<Step> {
        Expr::parse(s).unwrap().steps
    }

    #[test]
    fn slash_paths() {
        assert_eq!(
            steps("/a/b/0"),
            vec![
                Step::Key("a".into()),
                Step::Key("b".into()),
                Step::Key("0".into())
            ]
        );
        assert_eq!(
            steps("/a\\/b/+"),
            vec![Step::Key("a/b".into()), Step::Append]
        );
        assert_eq!(steps("/"), vec![]);
        assert_eq!(
            steps("a//b/"),
            vec![Step::Key("a".into()), Step::Key("b".into())]
        );
    }

    #[test]
    fn yq_paths() {
        assert_eq!(steps("."), vec![]);
        assert_eq!(
            steps(".system.fan[0].\"fan speed\""),
            vec![
                Step::Key("system".into()),
                Step::Key("fan".into()),
                Step::Index(0),
                Step::Key("fan speed".into())
            ]
        );
        assert_eq!(
            steps(".a[-1][]"),
            vec![Step::Key("a".into()), Step::Index(-1), Step::Any]
        );
        assert_eq!(steps(".a.*"), vec![Step::Key("a".into()), Step::Any]);
        assert_eq!(
            steps("..name"),
            vec![Step::Recurse, Step::Key("name".into())]
        );
        assert_eq!(
            steps(".list[+]"),
            vec![Step::Key("list".into()), Step::Append]
        );
        assert_eq!(
            steps(".a[\"x.y\"]"),
            vec![Step::Key("a".into()), Step::Key("x.y".into())]
        );
        assert_eq!(
            steps(".한글.키"),
            vec![Step::Key("한글".into()), Step::Key("키".into())]
        );
        let s = steps(".ifs[] | select(.name == \"eth0\").mtu");
        assert_eq!(s.len(), 4);
        assert_eq!(
            s[2],
            Step::Select(Cond {
                path: vec![Step::Key("name".into())],
                negate: false,
                value: "eth0".into()
            })
        );
        assert!(Expr::parse(".a[").is_err());
        assert!(Expr::parse(".a | foo").is_err());
    }

    #[test]
    fn key_predicates() {
        let kv = |v: &[(&str, Option<&str>)]| {
            Step::Keys(
                v.iter()
                    .map(|(k, v)| (k.to_string(), v.map(str::to_string)))
                    .collect(),
            )
        };
        assert_eq!(
            steps(".interfaces.interface[name=eth0].mtu"),
            vec![
                Step::Key("interfaces".into()),
                Step::Key("interface".into()),
                kv(&[("name", Some("eth0"))]),
                Step::Key("mtu".into())
            ]
        );
        assert_eq!(
            steps(".r[a=1][b = 'x y']")[1],
            kv(&[("a", Some("1")), ("b", Some("x y"))])
        );
        assert_eq!(
            steps(".r[a=1, b=\"2]\"]")[1],
            kv(&[("a", Some("1")), ("b", Some("2]"))])
        );
        assert_eq!(steps(".r[a=*]")[1], kv(&[("a", None)]));
        assert_eq!(steps(".dns[.=8.8.8.8]")[1], kv(&[(".", Some("8.8.8.8"))]));
        assert_eq!(
            steps(".if:interfaces")[0],
            Step::Key("if:interfaces".into())
        );
        assert_eq!(
            steps("/interfaces/interface[name=Ethernet1/2/3]/state"),
            vec![
                Step::Key("interfaces".into()),
                Step::Key("interface".into()),
                kv(&[("name", Some("Ethernet1/2/3"))]),
                Step::Key("state".into())
            ]
        );
        assert!(Expr::parse("/a[b=1").is_err());
        assert!(Expr::parse(".a[=1]").is_err());
        let p = Path::parse("/interfaces/interface[name=eth 0]/mtu").unwrap();
        assert_eq!(p.to_string(), ".interfaces.interface[name=\"eth 0\"].mtu");
        assert_eq!(p.to_slash(), "/interfaces/interface[name=\"eth 0\"]/mtu");
        assert_eq!(Path::parse(&p.to_slash()).unwrap(), p);
        assert_eq!(Path::parse(&p.to_string()).unwrap(), p);
        assert!(Expr::parse(".a[x=*]").unwrap().concrete_prefix().len() == 1);
        let (e, v) = parse_assignment("/a/l[k=x=y]/v=3").unwrap();
        assert_eq!(v.as_deref(), Some("3"));
        assert_eq!(e.steps[2], kv(&[("k", Some("x=y"))]));
    }

    #[test]
    fn assignment() {
        let (e, v) = parse_assignment("/a/b=1\n").unwrap();
        assert_eq!(e.steps.len(), 2);
        assert_eq!(v.as_deref(), Some("1"));
        let (e, v) = parse_assignment(".a.b = \"x = y\"").unwrap();
        assert_eq!(e.steps.len(), 2);
        assert_eq!(v.as_deref(), Some("x = y"));
        let (_, v) = parse_assignment(".a[] | select(.k == \"v\") .x = 3").unwrap();
        assert_eq!(v.as_deref(), Some("3"));
        let (_, v) = parse_assignment(".a.b").unwrap();
        assert_eq!(v, None);
        let (_, v) = parse_assignment("/a\\=b=c").unwrap();
        assert_eq!(v.as_deref(), Some("c"));
    }

    #[test]
    fn display() {
        let p = Path::from_segments([
            Seg::from("system"),
            Seg::from("fan speed"),
            Seg::Index(2),
            Seg::from("a/b"),
        ]);
        assert_eq!(p.to_string(), ".system.\"fan speed\"[2].\"a/b\"");
        assert_eq!(p.to_slash(), "/system/fan speed/2/a\\/b");
        assert_eq!(Path::root().to_string(), ".");
        assert_eq!(Path::parse(&p.to_string()).unwrap(), p);
        assert!(p.starts_with(&Path::parse("/system/fan speed/2").unwrap()));
    }

    #[test]
    fn a_member_with_the_name_of_an_operator_has_an_escape_in_a_slash_path() {
        for (name, text) in [("*", "\\*"), ("**", "\\**"), ("+", "\\+"), ("a*b", "a*b")] {
            let p = Path::from_segments([Seg::from("acl"), Seg::from(name)]);
            assert_eq!(p.to_slash(), format!("/acl/{text}"));
            assert_eq!(Path::parse(&p.to_slash()).unwrap(), p);
        }
        // without the escape, the text is an operator
        assert!(Path::parse("/acl/*").is_err());
        let mut db = crate::Ydb::new("t");
        for name in ["\\*", "bob"] {
            db.put(&format!("/acl/{name}"), crate::Node::scalar("x"))
                .unwrap();
        }
        let at = Path::from_segments([Seg::from("acl"), Seg::from("*")]);
        db.remove(&at.to_slash()).unwrap();
        let left = db.root().at_path(&Path::parse("/acl").unwrap()).unwrap();
        assert_eq!(left.entries().count(), 1);
    }
}
