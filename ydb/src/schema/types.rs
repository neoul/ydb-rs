//! YANG types: built-in types plus the restrictions of every derivation
//! level (`typedef` chains), and value checking.

use regex::Regex;

use crate::yang::{parse_yang_int, LeafType};

/// A qualified identity name: (module, identity).
pub type QName = (String, String);

/// A range bound.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Num {
    /// Integer bound.
    Int(i128),
    /// decimal64 bound.
    Dec(f64),
}

impl Num {
    fn f(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Dec(d) => d,
        }
    }
    fn le(self, o: Num) -> bool {
        match (self, o) {
            (Num::Int(a), Num::Int(b)) => a <= b,
            _ => self.f() <= o.f(),
        }
    }
}

/// The `error-message` and `error-app-tag` of a restriction (RFC 7950 §7.5.4).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ErrorText {
    /// `error-message`.
    pub message: Option<String>,
    /// `error-app-tag`.
    pub app_tag: Option<String>,
}

/// Why a value does not fit its type.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeError {
    /// What, for people.
    pub message: String,
    /// The `error-app-tag` of the restriction that failed, if it has one.
    pub app_tag: Option<String>,
}

impl std::fmt::Display for TypeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<String> for TypeError {
    fn from(message: String) -> TypeError {
        TypeError {
            message,
            app_tag: None,
        }
    }
}

impl ErrorText {
    /// The error of the restriction: its own text if it has one.
    fn error(&self, or: impl FnOnce() -> String) -> TypeError {
        TypeError {
            message: self.message.clone().unwrap_or_else(or),
            app_tag: self.app_tag.clone(),
        }
    }
}

/// A `pattern` restriction.
#[derive(Clone, Debug)]
pub struct Pattern {
    /// The pattern as written (XSD regular expression).
    pub source: String,
    /// `modifier invert-match`.
    pub invert: bool,
    /// Its `error-message` and `error-app-tag`.
    pub text: ErrorText,
    re: Option<Regex>,
}

/// A resolved YANG type.
#[derive(Clone, Debug)]
pub struct Type {
    /// The type name as written (`uint16`, `inet:ipv4-address`).
    pub name: String,
    /// The built-in type at the bottom of the typedef chain.
    pub base: LeafType,
    /// Module the leaf using this type belongs to (for unprefixed identities).
    pub module: String,
    /// `range` restrictions, one set per derivation level (all must hold).
    pub ranges: Vec<Vec<(Num, Num)>>,
    /// `length` restrictions, one set per level.
    pub lengths: Vec<Vec<(u64, u64)>>,
    /// The texts of `ranges`, in the same order; shorter if the last ones have none.
    pub range_texts: Vec<ErrorText>,
    /// The texts of `lengths`, in the same way.
    pub length_texts: Vec<ErrorText>,
    /// `pattern` restrictions (all must hold).
    pub patterns: Vec<Pattern>,
    /// Allowed `enum` names.
    pub enums: Option<Vec<String>>,
    /// Values of the `enum`s, in the order of `enums` (RFC 7950 §9.6.4.2).
    pub enum_values: Vec<i64>,
    /// Allowed `bit` names.
    pub bits: Option<Vec<String>>,
    /// Positions of the `bit`s, in the order of `bits` (RFC 7950 §9.7.4.2).
    pub bit_positions: Vec<u32>,
    /// decimal64 `fraction-digits`.
    pub fraction_digits: Option<u8>,
    /// Member types of a `union`.
    pub union: Vec<Type>,
    /// identityref `base`s.
    pub bases: Vec<QName>,
    /// leafref `path`.
    pub path: Option<String>,
    /// leafref `path`, parsed as XPath, with the module it is written in and that
    /// module's prefixes (RFC 7950 §9.9.2, §6.4.1). `None` if it does not parse, and
    /// for a type from the subset of a schema.
    pub(crate) path_expr: Option<std::sync::Arc<super::Condition>>,
    /// leafref / instance-identifier `require-instance`.
    pub require_instance: bool,
    /// Reject Unicode noncharacters in a `string` value (YANG 1.1, RFC 7950 §9.4).
    pub reject_noncharacters: bool,
    /// identityref: each text that the type accepts. Only a type from the subset of a schema
    /// has it (docs/peer-schema-design.md). It is then used in place of `bases`.
    pub allowed: Option<Vec<String>>,
    /// leafref: the type of the leaf that the path points to. Only a type from the subset of
    /// a schema has it. It is then used in place of `path`.
    pub target: Option<Box<Type>>,
}

impl Type {
    /// A built-in type without restrictions.
    pub fn builtin(base: LeafType, module: &str) -> Type {
        Type {
            name: base.name().to_owned(),
            base,
            module: module.to_owned(),
            ranges: Vec::new(),
            lengths: Vec::new(),
            patterns: Vec::new(),
            enums: None,
            enum_values: Vec::new(),
            bits: None,
            bit_positions: Vec::new(),
            fraction_digits: None,
            range_texts: Vec::new(),
            length_texts: Vec::new(),
            union: Vec::new(),
            bases: Vec::new(),
            path: None,
            path_expr: None,
            require_instance: true,
            reject_noncharacters: false,
            allowed: None,
            target: None,
        }
    }

    /// The texts of the restriction that was added last, of the kind `range`, `length` or
    /// `pattern`.
    pub fn set_error_text(&mut self, kind: &str, text: ErrorText) {
        match kind {
            "range" => {
                self.range_texts
                    .resize(self.ranges.len(), ErrorText::default());
                if let Some(last) = self.range_texts.last_mut() {
                    *last = text;
                }
            }
            "length" => {
                self.length_texts
                    .resize(self.lengths.len(), ErrorText::default());
                if let Some(last) = self.length_texts.last_mut() {
                    *last = text;
                }
            }
            _ => {
                if let Some(last) = self.patterns.last_mut() {
                    last.text = text;
                }
            }
        }
    }

    /// Parse and add a `range` restriction. Returns an error text on bad syntax.
    pub fn add_range(&mut self, expr: &str) -> Result<(), String> {
        let (lo, hi) = self.bounds();
        let dec = self.base == LeafType::Decimal64;
        let num = |s: &str| -> Result<Num, String> {
            match s.trim() {
                "min" => Ok(lo),
                "max" => Ok(hi),
                t if dec => t
                    .parse::<f64>()
                    .map(Num::Dec)
                    .map_err(|_| format!("bad range bound `{t}`")),
                t => parse_yang_int(t)
                    .map(Num::Int)
                    .ok_or_else(|| format!("bad range bound `{t}`")),
            }
        };
        let mut set = Vec::new();
        for part in expr.split('|') {
            let (a, b) = part.split_once("..").unwrap_or((part, part));
            set.push((num(a)?, num(b)?));
        }
        self.ranges.push(set);
        Ok(())
    }

    /// Parse and add a `length` restriction.
    pub fn add_length(&mut self, expr: &str) -> Result<(), String> {
        let num = |s: &str| -> Result<u64, String> {
            match s.trim() {
                "min" => Ok(0),
                "max" => Ok(u64::MAX),
                t => t.parse().map_err(|_| format!("bad length bound `{t}`")),
            }
        };
        let mut set = Vec::new();
        for part in expr.split('|') {
            let (a, b) = part.split_once("..").unwrap_or((part, part));
            set.push((num(a)?, num(b)?));
        }
        self.lengths.push(set);
        Ok(())
    }

    /// Add a `pattern`. Patterns the regex engine cannot express are kept
    /// but not enforced; the returned text says so.
    pub fn add_pattern(&mut self, source: &str, invert: bool) -> Option<String> {
        let (re, warn) = match regex::RegexBuilder::new(&xsd_to_regex(source))
            .size_limit(64 << 20)
            .build()
        {
            Ok(r) => (Some(r), None),
            Err(e) => (
                None,
                Some(format!("pattern `{source}` is not enforced: {e}")),
            ),
        };
        self.patterns.push(Pattern {
            source: source.to_owned(),
            invert,
            re,
            text: ErrorText::default(),
        });
        warn
    }

    fn bounds(&self) -> (Num, Num) {
        match self.base {
            LeafType::Decimal64 => {
                let fd = self.fraction_digits.unwrap_or(1) as i32;
                let m = i64::MAX as f64 / 10f64.powi(fd);
                (Num::Dec(-m - 1.0 / 10f64.powi(fd)), Num::Dec(m))
            }
            t => {
                let (lo, hi) = int_bounds(t).unwrap_or((i64::MIN as i128, u64::MAX as i128));
                (Num::Int(lo), Num::Int(hi))
            }
        }
    }

    /// Check `v` against everything this type says. Identityref and leafref
    /// need the schema and are checked through `env`.
    pub fn check(&self, v: &str, env: &dyn TypeEnv) -> Result<(), TypeError> {
        match self.base {
            LeafType::Union => {
                let mut errs = Vec::new();
                for m in &self.union {
                    match m.check(v, env) {
                        Ok(()) => return Ok(()),
                        Err(e) => errs.push(e.message),
                    }
                }
                return Err(format!(
                    "`{v}` matches no member of union {} ({})",
                    self.name,
                    errs.join("; ")
                )
                .into());
            }
            LeafType::Leafref => {
                return match (&self.target, &self.path) {
                    // the app-tag of the other leaf is not that of this one
                    (Some(t), _) => t.check(v, env).map_err(|e| TypeError::from(e.message)),
                    (None, Some(_)) => env.check_leafref(self, v).map_err(TypeError::from),
                    (None, None) => Ok(()),
                };
            }
            LeafType::Identityref => {
                if let Some(allowed) = &self.allowed {
                    return match allowed.iter().any(|a| a == v) {
                        true => Ok(()),
                        false => Err(format!("`{v}` is not an identity of this leaf").into()),
                    };
                }
                return env
                    .check_identity(v, &self.bases, &self.module)
                    .map_err(TypeError::from);
            }
            _ => {}
        }
        self.base.validate(v).map_err(|e| self.ctx(e))?;
        match self.base {
            LeafType::Decimal64 => {
                if let Some(fd) = self.fraction_digits {
                    let digits = v.split_once('.').map_or(0, |(_, f)| f.len());
                    if digits > fd as usize {
                        return Err(self.ctx(format!("`{v}` has more than {fd} fraction digits")));
                    }
                }
                let n = Num::Dec(
                    v.parse()
                        .map_err(|_| self.ctx(format!("`{v}` is not a decimal")))?,
                );
                self.check_ranges(n, v)?;
            }
            t if int_bounds(t).is_some() => {
                let n = Num::Int(
                    parse_yang_int(v)
                        .ok_or_else(|| self.ctx(format!("`{v}` is not an integer")))?,
                );
                self.check_ranges(n, v)?;
            }
            LeafType::String => {
                if self.reject_noncharacters {
                    if let Some(c) = v.chars().find(|c| super::parse::is_noncharacter(*c)) {
                        return Err(self.ctx(format!(
                            "the string contains the noncharacter U+{:04X}",
                            c as u32
                        )));
                    }
                }
                self.check_lengths(v.chars().count() as u64, v)?;
                for p in &self.patterns {
                    if let Some(re) = &p.re {
                        if re.is_match(v) == p.invert {
                            return Err(p.text.error(|| {
                                self.ctx(format!(
                                    "`{v}` {} pattern `{}`",
                                    if p.invert {
                                        "matches the excluded"
                                    } else {
                                        "does not match"
                                    },
                                    p.source
                                ))
                                .message
                            }));
                        }
                    }
                }
            }
            LeafType::Binary => {
                let n = base64_len(v).ok_or_else(|| self.ctx(format!("`{v}` is not base64")))?;
                self.check_lengths(n, v)?;
            }
            LeafType::Enumeration => {
                if let Some(en) = &self.enums {
                    if !en.iter().any(|e| e == v) {
                        return Err(self.ctx(format!("`{v}` is not one of: {}", en.join(", "))));
                    }
                }
            }
            LeafType::Bits => {
                if let Some(bits) = &self.bits {
                    let mut seen = Vec::new();
                    for b in v.split_whitespace() {
                        if !bits.iter().any(|x| x == b) {
                            return Err(self.ctx(format!(
                                "`{b}` is not a bit of {} ({})",
                                self.name,
                                bits.join(", ")
                            )));
                        }
                        if seen.contains(&b) {
                            return Err(self.ctx(format!("bit `{b}` is given twice")));
                        }
                        seen.push(b);
                    }
                }
            }
            LeafType::InstanceIdentifier => {
                if let Err(e) = instance_identifier_form(v) {
                    return Err(self.ctx(format!("`{v}` is not an instance-identifier: {e}")));
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn ctx(&self, msg: String) -> TypeError {
        if self.name == self.base.name() {
            msg.into()
        } else {
            format!("{msg} (type {})", self.name).into()
        }
    }

    fn check_ranges(&self, n: Num, v: &str) -> Result<(), TypeError> {
        for (i, set) in self.ranges.iter().enumerate() {
            if !set.iter().any(|(lo, hi)| lo.le(n) && n.le(*hi)) {
                let text = self.range_texts.get(i).cloned().unwrap_or_default();
                return Err(text.error(|| {
                    self.ctx(format!("`{v}` is outside range {}", fmt_ranges(set)))
                        .message
                }));
            }
        }
        Ok(())
    }

    fn check_lengths(&self, n: u64, v: &str) -> Result<(), TypeError> {
        for (i, set) in self.lengths.iter().enumerate() {
            if !set.iter().any(|(lo, hi)| *lo <= n && n <= *hi) {
                let s: Vec<String> = set
                    .iter()
                    .map(|(a, b)| {
                        if a == b {
                            a.to_string()
                        } else {
                            format!("{a}..{b}")
                        }
                    })
                    .collect();
                let text = self.length_texts.get(i).cloned().unwrap_or_default();
                return Err(text.error(|| {
                    self.ctx(format!("length of `{v}` is outside {}", s.join(" | ")))
                        .message
                }));
            }
        }
        Ok(())
    }

    /// Short description for tree output: the name, plus `-> path` for leafrefs.
    pub fn display(&self) -> String {
        match (&self.path, self.base) {
            (Some(p), LeafType::Leafref) => format!("-> {p}"),
            _ => self.name.clone(),
        }
    }
}

fn fmt_ranges(set: &[(Num, Num)]) -> String {
    let f = |n: Num| match n {
        Num::Int(i) => i.to_string(),
        Num::Dec(d) => d.to_string(),
    };
    set.iter()
        .map(|(a, b)| {
            if a == b {
                f(*a)
            } else {
                format!("{}..{}", f(*a), f(*b))
            }
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

fn int_bounds(t: LeafType) -> Option<(i128, i128)> {
    Some(match t {
        LeafType::Int8 => (i8::MIN as i128, i8::MAX as i128),
        LeafType::Int16 => (i16::MIN as i128, i16::MAX as i128),
        LeafType::Int32 => (i32::MIN as i128, i32::MAX as i128),
        LeafType::Int64 => (i64::MIN as i128, i64::MAX as i128),
        LeafType::Uint8 => (0, u8::MAX as i128),
        LeafType::Uint16 => (0, u16::MAX as i128),
        LeafType::Uint32 => (0, u32::MAX as i128),
        LeafType::Uint64 => (0, u64::MAX as i128),
        _ => return None,
    })
}

/// Decoded length of base64 text, or `None` if it is not base64.
fn base64_len(v: &str) -> Option<u64> {
    let s: Vec<u8> = v.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if s.len() % 4 != 0 {
        return None;
    }
    let pad = s.iter().rev().take_while(|b| **b == b'=').count();
    if pad > 2
        || !s[..s.len() - pad]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/')
    {
        return None;
    }
    Some((s.len() / 4 * 3 - pad) as u64)
}

/// Checks that need the schema.
pub trait TypeEnv {
    /// `value` is an identity derived from every one of `bases`.
    fn check_identity(&self, value: &str, bases: &[QName], module: &str) -> Result<(), String>;
    /// `value` is valid for the leaf that the `path` of the leafref type `ty` points to.
    fn check_leafref(&self, ty: &Type, value: &str) -> Result<(), String>;
}

/// No schema: identityref and leafref values are accepted.
pub struct NoEnv;

impl TypeEnv for NoEnv {
    fn check_identity(&self, _: &str, _: &[QName], _: &str) -> Result<(), String> {
        Ok(())
    }
    fn check_leafref(&self, _: &Type, _: &str) -> Result<(), String> {
        Ok(())
    }
}

/// Translate an XSD regular expression (YANG `pattern`) to the `regex`
/// crate's syntax: implicit anchoring, literal `^`/`$`, `\i`/`\c` classes
/// and character-class subtraction.
pub(crate) fn xsd_to_regex(p: &str) -> String {
    let mut out = String::from("^(?:");
    let chars: Vec<char> = p.chars().collect();
    let mut i = 0;
    let mut depth = 0usize; // character class nesting
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() => {
                let n = chars[i + 1];
                let (inner, outer) = match n {
                    'i' => ("\\p{L}_:", "[\\p{L}_:]"),
                    'I' => ("", "[^\\p{L}_:]"),
                    'c' => ("\\p{L}\\p{N}._:\\-", "[\\p{L}\\p{N}._:\\-]"),
                    'C' => ("", "[^\\p{L}\\p{N}._:\\-]"),
                    _ => ("", ""),
                };
                if !outer.is_empty() && (depth == 0 || !inner.is_empty()) {
                    out.push_str(if depth > 0 { inner } else { outer });
                } else {
                    out.push(c);
                    out.push(n);
                }
                i += 2;
                continue;
            }
            '[' => {
                depth += 1;
                out.push('[');
                if chars.get(i + 1) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
            }
            ']' if depth > 0 => {
                depth -= 1;
                out.push(']');
            }
            '-' if depth > 0 && chars.get(i + 1) == Some(&'[') => out.push_str("--"),
            '^' | '$' if depth == 0 => {
                out.push('\\');
                out.push(c);
            }
            '&' | '~' if depth > 0 => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
        i += 1;
    }
    out.push_str(")$");
    out
}

/// Check the form of an `instance-identifier` value (RFC 7950 §9.13, rule
/// `instance-identifier` of §14): steps `/[prefix:]name`, each with key predicates
/// `[name='v']`, one leaf-list predicate `[.='v']` or one position `[n]`.
pub(crate) fn instance_identifier_form(v: &str) -> Result<(), String> {
    let b = v.as_bytes();
    let mut i = 0;
    let ws = |i: &mut usize| {
        while *i < b.len() && (b[*i] == b' ' || b[*i] == b'\t') {
            *i += 1;
        }
    };
    // identifier = (ALPHA / "_") *(ALPHA / DIGIT / "_" / "-" / ".")
    let ident = |i: &mut usize| -> bool {
        if *i < b.len() && (b[*i].is_ascii_alphabetic() || b[*i] == b'_') {
            *i += 1;
            while *i < b.len() && (b[*i].is_ascii_alphanumeric() || b"_-.".contains(&b[*i])) {
                *i += 1;
            }
            true
        } else {
            false
        }
    };
    let node_id = |i: &mut usize| -> bool {
        if !ident(i) {
            return false;
        }
        if *i < b.len() && b[*i] == b':' {
            *i += 1;
            return ident(i);
        }
        true
    };
    let quoted = |i: &mut usize| -> bool {
        let Some(&q) = b.get(*i).filter(|&&c| c == b'\'' || c == b'"') else {
            return false;
        };
        match b[*i + 1..].iter().position(|&c| c == q) {
            Some(n) => {
                *i += n + 2;
                true
            }
            None => false,
        }
    };
    if b.is_empty() {
        return Err("it is empty".into());
    }
    while i < b.len() {
        if b[i] != b'/' {
            return Err(format!("`/` expected at {i}"));
        }
        i += 1;
        if !node_id(&mut i) {
            return Err(format!("a node name expected at {i}"));
        }
        // predicates: keys (one or more), or one `.` or one position
        let mut kind = None;
        while i < b.len() && b[i] == b'[' {
            i += 1;
            ws(&mut i);
            let this = if b.get(i) == Some(&b'.') {
                i += 1;
                "value"
            } else if b.get(i).is_some_and(u8::is_ascii_digit) {
                let start = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                if b[start] == b'0' {
                    return Err(format!("a position starts with 0 at {start}"));
                }
                "position"
            } else if node_id(&mut i) {
                "key"
            } else {
                return Err(format!("a predicate expected at {i}"));
            };
            if this != "position" {
                ws(&mut i);
                if b.get(i) != Some(&b'=') {
                    return Err(format!("`=` expected at {i}"));
                }
                i += 1;
                ws(&mut i);
                if !quoted(&mut i) {
                    return Err(format!("a quoted string expected at {i}"));
                }
            }
            ws(&mut i);
            if b.get(i) != Some(&b']') {
                return Err(format!("`]` expected at {i}"));
            }
            i += 1;
            if kind.is_some_and(|k| k != "key" || this != "key") {
                return Err("only key predicates can follow a predicate".into());
            }
            kind = Some(this);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(base: LeafType) -> Type {
        Type::builtin(base, "m")
    }

    #[test]
    fn ranges_lengths_patterns() {
        let mut a = t(LeafType::Uint16);
        a.add_range("1..100 | 200").unwrap();
        a.add_range("min..150 | 200..max").unwrap();
        assert!(a.check("50", &NoEnv).is_ok());
        assert!(a.check("200", &NoEnv).is_ok());
        assert!(a.check("120", &NoEnv).is_err());
        assert!(a.check("0", &NoEnv).is_err());
        let mut s = t(LeafType::String);
        s.add_length("1..5").unwrap();
        s.add_pattern("[a-z]+\\d?", false);
        s.add_pattern("x.*", true);
        assert!(s.check("ab1", &NoEnv).is_ok());
        assert!(s.check("abcdef", &NoEnv).is_err());
        assert!(s.check("ab12", &NoEnv).is_err(), "anchored");
        assert!(s.check("xy", &NoEnv).is_err(), "invert-match");
        let mut d = t(LeafType::Decimal64);
        d.fraction_digits = Some(2);
        d.add_range("0..1").unwrap();
        assert!(d.check("0.25", &NoEnv).is_ok());
        assert!(d.check("0.255", &NoEnv).is_err());
        assert!(d.check("1.5", &NoEnv).is_err());
    }

    #[test]
    fn enums_bits_union_binary() {
        let mut e = t(LeafType::Enumeration);
        e.enums = Some(vec!["up".into(), "down".into()]);
        assert!(e.check("up", &NoEnv).is_ok());
        assert!(e.check("testing", &NoEnv).is_err());
        let mut b = t(LeafType::Bits);
        b.bits = Some(vec!["a".into(), "b".into()]);
        assert!(b.check("a b", &NoEnv).is_ok());
        assert!(b.check("a a", &NoEnv).is_err());
        let mut u = t(LeafType::Union);
        u.union = vec![t(LeafType::Uint8), e.clone()];
        assert!(u.check("7", &NoEnv).is_ok());
        assert!(u.check("down", &NoEnv).is_ok());
        assert!(u.check("300", &NoEnv).is_err());
        let mut bin = t(LeafType::Binary);
        bin.add_length("3").unwrap();
        assert!(bin.check("aGkh", &NoEnv).is_ok());
        assert!(bin.check("aGk=", &NoEnv).is_err());
        assert!(bin.check("a*k=", &NoEnv).is_err());
    }

    #[test]
    fn xsd_translation() {
        // ietf-inet-types ipv4-address
        let p = "(([0-9]|[1-9][0-9]|1[0-9][0-9]|2[0-4][0-9]|25[0-5])\\.){3}([0-9]|[1-9][0-9]|1[0-9][0-9]|2[0-4][0-9]|25[0-5])(%[\\p{N}\\p{L}]+)?";
        let re = Regex::new(&xsd_to_regex(p)).unwrap();
        assert!(re.is_match("192.0.2.1"));
        assert!(re.is_match("10.0.0.1%eth0"));
        assert!(!re.is_match("256.0.0.1"));
        let re = Regex::new(&xsd_to_regex("[a-z-[aeiou]]+")).unwrap();
        assert!(re.is_match("xyz") && !re.is_match("xaz"));
        let re = Regex::new(&xsd_to_regex("\\i\\c*")).unwrap();
        assert!(re.is_match("_ab-1") && !re.is_match("1ab"));
        let re = Regex::new(&xsd_to_regex("a$b^")).unwrap();
        assert!(re.is_match("a$b^"));
    }
}
