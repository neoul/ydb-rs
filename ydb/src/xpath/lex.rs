//! XPath 1.0 §3.7: tokens, with the rules that tell `*` the operator from `*`
//! the name test, and `and`/`or`/`mod`/`div` the operators from names.

use super::{err, XPathError};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Tok {
    LParen,
    RParen,
    LBracket,
    RBracket,
    Dot,
    DotDot,
    At,
    Comma,
    ColonColon,
    Slash,
    SlashSlash,
    Pipe,
    Plus,
    Minus,
    Eq,
    Neq,
    Lt,
    Le,
    Gt,
    Ge,
    /// `*` as the multiplication operator.
    Multiply,
    /// `*` as a name test.
    Star,
    /// `and`, `or`, `mod`, `div` where an operator is expected.
    OpName(String),
    /// An NCName, a QName, or `prefix:*`.
    Name(String),
    Literal(String),
    Number(f64),
    Var(String),
}

/// Whether the token before makes the next `*` or name an operator: it must not
/// be absent, `@`, `::`, `(`, `[`, `,` or an operator (§3.7).
fn operator_expected(prev: Option<&Tok>) -> bool {
    use Tok::*;
    match prev {
        None => false,
        Some(t) => !matches!(
            t,
            At | ColonColon
                | LParen
                | LBracket
                | Comma
                | Slash
                | SlashSlash
                | Pipe
                | Plus
                | Minus
                | Eq
                | Neq
                | Lt
                | Le
                | Gt
                | Ge
                | Multiply
                | OpName(_)
        ),
    }
}

fn name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

pub(super) fn lex(src: &str) -> Result<Vec<Tok>, XPathError> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out: Vec<Tok> = Vec::new();
    let at = |i: usize| c.get(i).copied();
    while i < c.len() {
        let ch = c[i];
        if matches!(ch, ' ' | '\t' | '\r' | '\n') {
            i += 1;
            continue;
        }
        let op = operator_expected(out.last());
        let tok = match ch {
            '(' => {
                i += 1;
                Tok::LParen
            }
            ')' => {
                i += 1;
                Tok::RParen
            }
            '[' => {
                i += 1;
                Tok::LBracket
            }
            ']' => {
                i += 1;
                Tok::RBracket
            }
            '@' => {
                i += 1;
                Tok::At
            }
            ',' => {
                i += 1;
                Tok::Comma
            }
            '|' => {
                i += 1;
                Tok::Pipe
            }
            '+' => {
                i += 1;
                Tok::Plus
            }
            '-' => {
                i += 1;
                Tok::Minus
            }
            '=' => {
                i += 1;
                Tok::Eq
            }
            '!' if at(i + 1) == Some('=') => {
                i += 2;
                Tok::Neq
            }
            '<' => {
                if at(i + 1) == Some('=') {
                    i += 2;
                    Tok::Le
                } else {
                    i += 1;
                    Tok::Lt
                }
            }
            '>' => {
                if at(i + 1) == Some('=') {
                    i += 2;
                    Tok::Ge
                } else {
                    i += 1;
                    Tok::Gt
                }
            }
            '/' => {
                if at(i + 1) == Some('/') {
                    i += 2;
                    Tok::SlashSlash
                } else {
                    i += 1;
                    Tok::Slash
                }
            }
            ':' if at(i + 1) == Some(':') => {
                i += 2;
                Tok::ColonColon
            }
            '*' => {
                i += 1;
                if op {
                    Tok::Multiply
                } else {
                    Tok::Star
                }
            }
            '"' | '\'' => {
                let q = ch;
                let start = i + 1;
                let mut j = start;
                while j < c.len() && c[j] != q {
                    j += 1;
                }
                if j >= c.len() {
                    return err("unterminated string literal");
                }
                i = j + 1;
                Tok::Literal(c[start..j].iter().collect())
            }
            '.' if at(i + 1).is_some_and(|d| d.is_ascii_digit()) => number(&c, &mut i)?,
            '.' => {
                if at(i + 1) == Some('.') {
                    i += 2;
                    Tok::DotDot
                } else {
                    i += 1;
                    Tok::Dot
                }
            }
            d if d.is_ascii_digit() => number(&c, &mut i)?,
            '$' => {
                i += 1;
                let n = qname(&c, &mut i)?;
                Tok::Var(n)
            }
            n if name_start(n) => {
                let name = ncname(&c, &mut i);
                if op {
                    Tok::OpName(name)
                } else if at(i) == Some(':') && at(i + 1) != Some(':') {
                    // prefix:local or prefix:*
                    i += 1;
                    if at(i) == Some('*') {
                        i += 1;
                        Tok::Name(format!("{name}:*"))
                    } else if at(i).is_some_and(name_start) {
                        let local = ncname(&c, &mut i);
                        Tok::Name(format!("{name}:{local}"))
                    } else {
                        return err(format!("a name must follow `{name}:`"));
                    }
                } else {
                    Tok::Name(name)
                }
            }
            other => return err(format!("unexpected character `{other}`")),
        };
        out.push(tok);
    }
    Ok(out)
}

fn ncname(c: &[char], i: &mut usize) -> String {
    let start = *i;
    while *i < c.len() && name_char(c[*i]) {
        *i += 1;
    }
    c[start..*i].iter().collect()
}

fn qname(c: &[char], i: &mut usize) -> Result<String, XPathError> {
    if !c.get(*i).copied().is_some_and(name_start) {
        return err("a name must follow `$`");
    }
    let mut n = ncname(c, i);
    if c.get(*i) == Some(&':') && c.get(*i + 1).copied().is_some_and(name_start) {
        *i += 1;
        n = format!("{n}:{}", ncname(c, i));
    }
    Ok(n)
}

fn number(c: &[char], i: &mut usize) -> Result<Tok, XPathError> {
    let start = *i;
    while *i < c.len() && c[*i].is_ascii_digit() {
        *i += 1;
    }
    if c.get(*i) == Some(&'.') {
        *i += 1;
        while *i < c.len() && c[*i].is_ascii_digit() {
            *i += 1;
        }
    }
    let text: String = c[start..*i].iter().collect();
    text.parse::<f64>()
        .map(Tok::Number)
        .map_err(|_| XPathError(format!("bad number `{text}`")))
}
