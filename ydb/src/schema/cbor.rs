//! CBOR encoding of YANG data with names as keys (RFC 9254 §3.3, §4, §6),
//! driven by the schema. A container-like node is a map keyed by text names
//! (qualified as in RFC 7951 §4), a list an array of maps, a leaf-list an array,
//! and each leaf has the CBOR type its YANG type calls for (§6): integers as
//! integers (64-bit ones too), decimal64 as tag 4, `empty` as null, `binary` as
//! a byte string, enumeration as its integer value, bits as the byte-string
//! form of §6.7; inside a `union` enumeration, bits, identityref and
//! instance-identifier are text with tags 44, 43, 45 and 46.
//!
//! RFC 9254 sections read: §3, §3.3, §4.1 to §4.3, §6 (all of it), §9.3. Not read:
//! §4.4 to §4.6 and §5 (list and anydata details, `yang-data`), §6.13.1, §7.
//! Not supported: SIDs as keys or values (§3.2 needs `.sid` files, RFC 9595),
//! tag 47, `yang-data`, `anyxml` tagging, half-precision floats.
//! Decoding accepts indefinite-length items (§3).

use serde_json::{Map, Value as J};

use super::json::MountAt;
use super::types::Type;
use super::{data_child, data_names, leafref_names, Found, SKind, SNode, SchemaSet};
use crate::error::{Error, Result};
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::yang::LeafType;

/// A CBOR data item (RFC 8949), as far as YANG data needs.
#[derive(Clone, Debug, PartialEq)]
pub enum Cbor {
    /// Unsigned or negative integer (major types 0 and 1).
    Int(i128),
    /// Byte string (major type 2).
    Bytes(Vec<u8>),
    /// Text string (major type 3).
    Text(String),
    /// Array (major type 4).
    Array(Vec<Cbor>),
    /// Map (major type 5), in the order written.
    Map(Vec<(Cbor, Cbor)>),
    /// Tagged item (major type 6).
    Tag(u64, Box<Cbor>),
    /// `true` or `false`.
    Bool(bool),
    /// `null`.
    Null,
    /// Single or double precision float.
    Float(f64),
}

fn bad<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error::Validation(format!("CBOR: {}", msg.into())))
}

// --- bytes <-> Cbor ------------------------------------------------------------

impl Cbor {
    /// The encoding with definite lengths and the shortest integer forms.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut Vec<u8>) {
        fn head(out: &mut Vec<u8>, major: u8, n: u64) {
            let m = major << 5;
            match n {
                0..=23 => out.push(m | n as u8),
                24..=0xff => out.extend([m | 24, n as u8]),
                0x100..=0xffff => {
                    out.push(m | 25);
                    out.extend((n as u16).to_be_bytes());
                }
                0x1_0000..=0xffff_ffff => {
                    out.push(m | 26);
                    out.extend((n as u32).to_be_bytes());
                }
                _ => {
                    out.push(m | 27);
                    out.extend(n.to_be_bytes());
                }
            }
        }
        match self {
            Cbor::Int(n) if *n >= 0 => head(out, 0, *n as u64),
            Cbor::Int(n) => head(out, 1, (-1 - *n) as u64),
            Cbor::Bytes(b) => {
                head(out, 2, b.len() as u64);
                out.extend(b);
            }
            Cbor::Text(t) => {
                head(out, 3, t.len() as u64);
                out.extend(t.as_bytes());
            }
            Cbor::Array(a) => {
                head(out, 4, a.len() as u64);
                a.iter().for_each(|x| x.write(out));
            }
            Cbor::Map(m) => {
                head(out, 5, m.len() as u64);
                for (k, v) in m {
                    k.write(out);
                    v.write(out);
                }
            }
            Cbor::Tag(t, x) => {
                head(out, 6, *t);
                x.write(out);
            }
            Cbor::Bool(b) => out.push(if *b { 0xf5 } else { 0xf4 }),
            Cbor::Null => out.push(0xf6),
            Cbor::Float(f) => {
                out.push(0xfb);
                out.extend(f.to_be_bytes());
            }
        }
    }

    /// Decode exactly one item; trailing bytes are an error.
    pub fn from_bytes(b: &[u8]) -> Result<Cbor> {
        let mut r = Rd { b, i: 0 };
        let v = r.item(0)?;
        if r.i != b.len() {
            return bad("bytes after the data item");
        }
        Ok(v)
    }
}

struct Rd<'a> {
    b: &'a [u8],
    i: usize,
}

impl Rd<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        if self.b.len() - self.i < n {
            return bad("data ends inside an item");
        }
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }

    fn arg(&mut self, info: u8) -> Result<Option<u64>> {
        Ok(Some(match info {
            0..=23 => info as u64,
            24 => self.take(1)?[0] as u64,
            25 => u16::from_be_bytes(self.take(2)?.try_into().unwrap()) as u64,
            26 => u32::from_be_bytes(self.take(4)?.try_into().unwrap()) as u64,
            27 => u64::from_be_bytes(self.take(8)?.try_into().unwrap()),
            31 => return Ok(None),
            _ => return bad(format!("reserved additional information {info}")),
        }))
    }

    fn brk(&mut self) -> bool {
        if self.b.get(self.i) == Some(&0xff) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn item(&mut self, depth: usize) -> Result<Cbor> {
        if depth > 64 {
            return bad("nesting is too deep");
        }
        let ib = self.take(1)?[0];
        let (major, info) = (ib >> 5, ib & 31);
        if major == 7 {
            return match info {
                20 => Ok(Cbor::Bool(false)),
                21 => Ok(Cbor::Bool(true)),
                22 => Ok(Cbor::Null),
                26 => Ok(Cbor::Float(
                    f32::from_be_bytes(self.take(4)?.try_into().unwrap()) as f64,
                )),
                27 => Ok(Cbor::Float(f64::from_be_bytes(
                    self.take(8)?.try_into().unwrap(),
                ))),
                _ => bad(format!("simple value or float {info} is not supported")),
            };
        }
        let n = self.arg(info)?;
        match (major, n) {
            (0, Some(n)) => Ok(Cbor::Int(n as i128)),
            (1, Some(n)) => Ok(Cbor::Int(-1 - n as i128)),
            (2, Some(n)) => Ok(Cbor::Bytes(self.take(n as usize)?.to_vec())),
            (3, Some(n)) => String::from_utf8(self.take(n as usize)?.to_vec())
                .map(Cbor::Text)
                .or_else(|_| bad("text is not UTF-8")),
            (2, None) | (3, None) => {
                let mut acc = Vec::new();
                while !self.brk() {
                    match self.item(depth + 1)? {
                        Cbor::Bytes(b) if major == 2 => acc.extend(b),
                        Cbor::Text(t) if major == 3 => acc.extend(t.into_bytes()),
                        _ => return bad("a chunk of an indefinite string has the wrong type"),
                    }
                }
                if major == 2 {
                    Ok(Cbor::Bytes(acc))
                } else {
                    String::from_utf8(acc)
                        .map(Cbor::Text)
                        .or_else(|_| bad("text is not UTF-8"))
                }
            }
            (4, n) => {
                let mut v = Vec::new();
                match n {
                    Some(n) => {
                        for _ in 0..n {
                            v.push(self.item(depth + 1)?);
                        }
                    }
                    None => {
                        while !self.brk() {
                            v.push(self.item(depth + 1)?);
                        }
                    }
                }
                Ok(Cbor::Array(v))
            }
            (5, n) => {
                let mut v = Vec::new();
                match n {
                    Some(n) => {
                        for _ in 0..n {
                            let k = self.item(depth + 1)?;
                            v.push((k, self.item(depth + 1)?));
                        }
                    }
                    None => {
                        while !self.brk() {
                            let k = self.item(depth + 1)?;
                            v.push((k, self.item(depth + 1)?));
                        }
                    }
                }
                Ok(Cbor::Map(v))
            }
            (6, Some(t)) => Ok(Cbor::Tag(t, Box::new(self.item(depth + 1)?))),
            _ => bad("an indefinite length is not allowed here"),
        }
    }
}

// --- base64 (RFC 7951 §6.6 writes `binary` as base64) -------------------------------

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_encode(b: &[u8]) -> String {
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let t: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace()).collect();
    if t.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::new();
    for c in t.chunks(4) {
        let pad = c.iter().rev().take_while(|&&x| x == b'=').count();
        if pad > 2 {
            return None;
        }
        let mut n = 0u32;
        for &x in &c[..4 - pad] {
            n = n << 6 | B64.iter().position(|&y| y == x)? as u32;
        }
        n <<= 6 * pad as u32;
        out.extend(&n.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
}

// --- value conversions (RFC 9254 §6) ---------------------------------------------------

/// decimal64 text to the decimal fraction `[exponent, mantissa]` (§6.3).
fn dec_to_cbor(t: &str) -> Option<Cbor> {
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let (i, f) = body.split_once('.').unwrap_or((body, ""));
    if i.is_empty() && f.is_empty() || !(i.bytes().chain(f.bytes())).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let m: i128 = format!("{i}{f}").parse().ok()?;
    Some(Cbor::Tag(
        4,
        Box::new(Cbor::Array(vec![
            Cbor::Int(-(f.len() as i128)),
            Cbor::Int(if neg { -m } else { m }),
        ])),
    ))
}

fn dec_from_cbor(c: &Cbor) -> Option<String> {
    let Cbor::Tag(4, x) = c else { return None };
    let Cbor::Array(a) = &**x else { return None };
    let [Cbor::Int(e), Cbor::Int(m)] = a.as_slice() else {
        return None;
    };
    let (neg, digits) = (*m < 0, m.unsigned_abs().to_string());
    let body = if *e >= 0 {
        format!("{digits}{}.0", "0".repeat(*e as usize))
    } else {
        let f = (-*e) as usize;
        let d = format!("{digits:0>w$}", w = f + 1);
        let (i, fr) = d.split_at(d.len() - f);
        format!("{i}.{fr}")
    };
    Some(if neg { format!("-{body}") } else { body })
}

/// The byte-string form of a set of bit positions (§6.7): byte strings that do
/// not end in a zero byte, with the number of zero bytes between them as an integer.
fn bits_to_cbor(positions: &[u32]) -> Cbor {
    let Some(&max) = positions.iter().max() else {
        return Cbor::Bytes(Vec::new());
    };
    let mut raw = vec![0u8; max as usize / 8 + 1];
    for p in positions {
        raw[*p as usize / 8] |= 1 << (p % 8);
    }
    let mut parts: Vec<Cbor> = Vec::new();
    let mut i = 0;
    while i < raw.len() {
        let zeros = raw[i..].iter().take_while(|&&b| b == 0).count();
        if zeros > 0 {
            parts.push(Cbor::Int(zeros as i128));
            i += zeros;
            continue;
        }
        let run = raw[i..].iter().take_while(|&&b| b != 0).count();
        parts.push(Cbor::Bytes(raw[i..i + run].to_vec()));
        i += run;
    }
    if parts.len() == 1 {
        parts.pop().unwrap()
    } else {
        Cbor::Array(parts)
    }
}

/// Bit positions from the forms of §6.7; `None` when the array breaks its rules
/// (integers and byte strings must alternate, integers are positive, the last
/// item is a byte string).
fn bits_from_cbor(c: &Cbor) -> Option<Vec<u32>> {
    let parts: Vec<&Cbor> = match c {
        Cbor::Bytes(_) => vec![c],
        Cbor::Array(a) => a.iter().collect(),
        _ => return None,
    };
    let mut out = Vec::new();
    let mut offset = 0u64;
    let mut prev_int: Option<bool> = None;
    for p in &parts {
        match p {
            Cbor::Int(k) if *k > 0 && prev_int != Some(true) => {
                offset += *k as u64 * 8;
                prev_int = Some(true);
            }
            Cbor::Bytes(b) if prev_int != Some(false) => {
                for (i, byte) in b.iter().enumerate() {
                    for bit in 0..8 {
                        if byte & (1 << bit) != 0 {
                            out.push((offset + i as u64 * 8 + bit) as u32);
                        }
                    }
                }
                offset += b.len() as u64 * 8;
                prev_int = Some(false);
            }
            _ => return None,
        }
    }
    if prev_int == Some(true) {
        return None;
    }
    Some(out)
}

fn tagged(in_union: bool, tag: u64, c: Cbor) -> Cbor {
    if in_union {
        Cbor::Tag(tag, Box::new(c))
    } else {
        c
    }
}

impl SchemaSet {
    /// RFC 9254 CBOR (names as keys) of the data at `at`, shaped as
    /// [`SchemaSet::to_json`] shapes its JSON.
    pub fn to_cbor(&self, data: &Node, at: &Path) -> Result<Vec<u8>> {
        self.encode_cbor_with(data, at, &|_| None)
    }

    pub(crate) fn encode_cbor_with(
        &self,
        data: &Node,
        at: &Path,
        mounts: MountAt<'_>,
    ) -> Result<Vec<u8>> {
        let j = self.encode_with(
            data,
            at,
            super::json::Enc {
                mounts,
                meta: false,
            },
        )?;
        Ok(self.top_to_cbor(&j, at, mounts)?.to_bytes())
    }

    /// Read CBOR written by [`SchemaSet::to_cbor`] for the node at `at`.
    pub fn from_cbor(&self, bytes: &[u8], at: &Path) -> Result<Node> {
        self.decode_cbor_with(bytes, at, &|_| None)
    }

    pub(crate) fn decode_cbor_with(
        &self,
        bytes: &[u8],
        at: &Path,
        mounts: MountAt<'_>,
    ) -> Result<Node> {
        let c = Cbor::from_bytes(bytes)?;
        let j = self.top_from_cbor(&c, at, mounts)?;
        self.decode_with(&j, at, mounts)
    }

    fn top_to_cbor(&self, j: &J, at: &Path, mounts: MountAt<'_>) -> Result<Cbor> {
        let J::Object(o) = j else {
            return bad("an object is expected");
        };
        match self.find(at) {
            Some(Found::Root) => self.obj_to_cbor(o, &self.roots, None, at, mounts),
            Some(Found::Node(s)) | Some(Found::Entry(s)) => {
                let pm = self.parent_module(&at.parent());
                let mut out = Vec::new();
                for (name, v) in o {
                    let _ = self.resolve(name, std::slice::from_ref(s), pm.as_deref(), at)?;
                    out.push((
                        Cbor::Text(name.clone()),
                        self.node_to_cbor(v, s, at, mounts)?,
                    ));
                }
                Ok(Cbor::Map(out))
            }
            _ => bad(format!("{at}: not a container, list, list entry or leaf")),
        }
    }

    fn top_from_cbor(&self, c: &Cbor, at: &Path, mounts: MountAt<'_>) -> Result<J> {
        let Cbor::Map(m) = c else {
            return bad("a map is expected");
        };
        match self.find(at) {
            Some(Found::Root) => Ok(J::Object(self.obj_from_cbor(
                m,
                &self.roots,
                None,
                at,
                mounts,
            )?)),
            Some(Found::Node(s)) | Some(Found::Entry(s)) => {
                let pm = self.parent_module(&at.parent());
                let mut out = Map::new();
                for (k, v) in m {
                    let name = key_name(k)?;
                    let _ = self.resolve(&name, std::slice::from_ref(s), pm.as_deref(), at)?;
                    out.insert(name, self.node_from_cbor(v, s, at, mounts)?);
                }
                Ok(J::Object(out))
            }
            _ => bad(format!("{at}: not a container, list, list entry or leaf")),
        }
    }

    // -- JSON shape -> CBOR ----------------------------------------------------

    fn obj_to_cbor(
        &self,
        o: &Map<String, J>,
        schema: &[SNode],
        pm: Option<&str>,
        at: &Path,
        mounts: MountAt<'_>,
    ) -> Result<Cbor> {
        let mut out = Vec::new();
        for (name, v) in o {
            let p = at.join(Seg::Key(name.clone()));
            if data_child(schema, name).is_none() {
                if let (Some(m), J::Object(mo)) = (mounts(&p), v) {
                    out.push((
                        Cbor::Text(name.clone()),
                        m.obj_to_cbor(mo, &m.roots, None, &p, mounts)?,
                    ));
                    continue;
                }
            }
            let s = self.resolve(name, schema, pm, at)?;
            let p = at.join(Seg::Key(s.name.clone()));
            out.push((
                Cbor::Text(name.clone()),
                self.node_to_cbor(v, s, &p, mounts)?,
            ));
        }
        Ok(Cbor::Map(out))
    }

    fn node_to_cbor(&self, v: &J, s: &SNode, at: &Path, mounts: MountAt<'_>) -> Result<Cbor> {
        match (&s.kind, v) {
            (SKind::Container { .. }, J::Object(o)) => match mounts(at) {
                Some(m) => m.obj_to_cbor(o, &m.roots, None, at, mounts),
                None => self.obj_to_cbor(o, &s.children, Some(&s.module), at, mounts),
            },
            (SKind::List { .. }, J::Array(a)) => {
                let mut items = Vec::new();
                for e in a {
                    let J::Object(o) = e else {
                        return bad(format!("{at}: a list entry is an object"));
                    };
                    let ea = entry_at(s, at, |k| key_text_j(o, &s.module, k));
                    items.push(self.obj_to_cbor(o, &s.children, Some(&s.module), &ea, mounts)?);
                }
                Ok(Cbor::Array(items))
            }
            (SKind::LeafList { ty, .. }, J::Array(a)) => {
                let leaf = data_names(at);
                a.iter()
                    .map(|x| self.val_to_cbor(ty, x, &leaf, false, 0))
                    .collect::<Result<_>>()
                    .map(Cbor::Array)
            }
            (SKind::Leaf { ty, .. }, _) => {
                if let (Some(m), J::Object(o)) = (mounts(at), v) {
                    return m.obj_to_cbor(o, &m.roots, None, at, mounts);
                }
                self.val_to_cbor(ty, v, &data_names(at), false, 0)
            }
            (SKind::Container { .. } | SKind::List { .. } | SKind::LeafList { .. }, _) => {
                bad(format!("{at}: unexpected JSON shape"))
            }
            _ => Ok(generic_to_cbor(v)),
        }
    }

    fn val_to_cbor(
        &self,
        ty: &Type,
        v: &J,
        leaf: &[String],
        in_union: bool,
        depth: usize,
    ) -> Result<Cbor> {
        let fail = || -> Result<Cbor> { bad(format!("`{v}` does not fit type `{}`", ty.name)) };
        if depth > 16 {
            return fail();
        }
        fn text(v: &J) -> Option<&str> {
            match v {
                J::String(s) => Some(s.as_str()),
                _ => None,
            }
        }
        match ty.base {
            LeafType::Leafref => {
                let Some(names) = leafref_names(ty, leaf) else {
                    return fail();
                };
                match self.find_names(&names).map(|n| &n.kind) {
                    Some(SKind::Leaf { ty: t, .. } | SKind::LeafList { ty: t, .. }) => {
                        self.val_to_cbor(t, v, &names, in_union, depth + 1)
                    }
                    _ => fail(),
                }
            }
            LeafType::Union => {
                let env = super::data::Env {
                    set: self,
                    leaf: leaf.to_vec(),
                };
                for m in &ty.union {
                    if let Some(t) = self.text_from_json(m, v, leaf, depth + 1) {
                        if m.check(&t, &env).is_ok() {
                            return self.val_to_cbor(m, v, leaf, true, depth + 1);
                        }
                    }
                }
                fail()
            }
            LeafType::Int8
            | LeafType::Int16
            | LeafType::Int32
            | LeafType::Uint8
            | LeafType::Uint16
            | LeafType::Uint32 => match v {
                J::Number(n) => n
                    .as_i64()
                    .map(|n| Cbor::Int(n as i128))
                    .or_else(|| n.as_u64().map(|n| Cbor::Int(n as i128)))
                    .map_or_else(fail, Ok),
                _ => fail(),
            },
            LeafType::Int64 | LeafType::Uint64 => text(v)
                .and_then(|s| s.parse::<i128>().ok())
                .map_or_else(fail, |n| Ok(Cbor::Int(n))),
            LeafType::Decimal64 => text(v).and_then(dec_to_cbor).map_or_else(fail, Ok),
            LeafType::Boolean => match v {
                J::Bool(b) => Ok(Cbor::Bool(*b)),
                _ => fail(),
            },
            LeafType::Empty => Ok(Cbor::Null),
            LeafType::Binary => text(v)
                .and_then(b64_decode)
                .map_or_else(fail, |b| Ok(Cbor::Bytes(b))),
            LeafType::Enumeration => {
                let Some(name) = text(v) else { return fail() };
                if in_union {
                    return Ok(tagged(true, 44, Cbor::Text(name.to_owned())));
                }
                let idx = ty
                    .enums
                    .as_ref()
                    .and_then(|e| e.iter().position(|n| n == name));
                match idx.and_then(|i| ty.enum_values.get(i)) {
                    Some(n) => Ok(Cbor::Int(*n as i128)),
                    None => fail(),
                }
            }
            LeafType::Bits => {
                let Some(t) = text(v) else { return fail() };
                if in_union {
                    return Ok(tagged(true, 43, Cbor::Text(t.to_owned())));
                }
                let names = ty.bits.clone().unwrap_or_default();
                let mut ps = Vec::new();
                for w in t.split_whitespace() {
                    match names
                        .iter()
                        .position(|n| n == w)
                        .and_then(|i| ty.bit_positions.get(i))
                    {
                        Some(p) => ps.push(*p),
                        None => return fail(),
                    }
                }
                Ok(bits_to_cbor(&ps))
            }
            LeafType::Identityref => text(v)
                .map(|s| tagged(in_union, 45, Cbor::Text(s.to_owned())))
                .map_or_else(fail, Ok),
            LeafType::InstanceIdentifier => text(v)
                .map(|s| tagged(in_union, 46, Cbor::Text(s.to_owned())))
                .map_or_else(fail, Ok),
            _ => text(v)
                .map(|s| Cbor::Text(s.to_owned()))
                .map_or_else(fail, Ok),
        }
    }

    // -- CBOR -> JSON shape -----------------------------------------------------

    fn obj_from_cbor(
        &self,
        m: &[(Cbor, Cbor)],
        schema: &[SNode],
        pm: Option<&str>,
        at: &Path,
        mounts: MountAt<'_>,
    ) -> Result<Map<String, J>> {
        let mut out = Map::new();
        for (k, v) in m {
            let name = key_name(k)?;
            let p = at.join(Seg::Key(name.clone()));
            if data_child(schema, &name).is_none() {
                if let (Some(ms), Cbor::Map(mm)) = (mounts(&p), v) {
                    out.insert(
                        name,
                        J::Object(ms.obj_from_cbor(mm, &ms.roots, None, &p, mounts)?),
                    );
                    continue;
                }
            }
            let s = self.resolve(&name, schema, pm, at)?;
            let p = at.join(Seg::Key(s.name.clone()));
            let j = self.node_from_cbor(v, s, &p, mounts)?;
            if out.insert(name.clone(), j).is_some() {
                return bad(format!("{at}: key `{name}` occurs twice"));
            }
        }
        Ok(out)
    }

    fn node_from_cbor(&self, v: &Cbor, s: &SNode, at: &Path, mounts: MountAt<'_>) -> Result<J> {
        match (&s.kind, v) {
            (SKind::Container { .. }, Cbor::Map(m)) => Ok(J::Object(match mounts(at) {
                Some(ms) => ms.obj_from_cbor(m, &ms.roots, None, at, mounts)?,
                None => self.obj_from_cbor(m, &s.children, Some(&s.module), at, mounts)?,
            })),
            (SKind::List { .. }, Cbor::Array(a)) => {
                let mut items = Vec::new();
                for e in a {
                    let Cbor::Map(m) = e else {
                        return bad(format!("{at}: a list entry is a map"));
                    };
                    let ea = entry_at(s, at, |k| key_text_c(m, &s.module, k));
                    items.push(J::Object(self.obj_from_cbor(
                        m,
                        &s.children,
                        Some(&s.module),
                        &ea,
                        mounts,
                    )?));
                }
                Ok(J::Array(items))
            }
            (SKind::LeafList { ty, .. }, Cbor::Array(a)) => {
                let leaf = data_names(at);
                a.iter()
                    .map(|x| self.val_from_cbor(ty, x, &leaf, false, 0, at))
                    .collect::<Result<_>>()
                    .map(J::Array)
            }
            (SKind::Leaf { ty, .. }, _) => {
                if let (Some(ms), Cbor::Map(m)) = (mounts(at), v) {
                    return Ok(J::Object(ms.obj_from_cbor(m, &ms.roots, None, at, mounts)?));
                }
                self.val_from_cbor(ty, v, &data_names(at), false, 0, at)
            }
            (SKind::Container { .. } | SKind::List { .. } | SKind::LeafList { .. }, _) => bad(
                format!("{at}: this CBOR type does not fit the node (RFC 9254 §4)"),
            ),
            _ => generic_from_cbor(v),
        }
    }

    fn val_from_cbor(
        &self,
        ty: &Type,
        v: &Cbor,
        leaf: &[String],
        in_union: bool,
        depth: usize,
        at: &Path,
    ) -> Result<J> {
        let fail = || -> Result<J> {
            bad(format!(
                "{at}: this CBOR item is not valid for type `{}` (RFC 9254 §6)",
                ty.name
            ))
        };
        if depth > 16 {
            return fail();
        }
        let inner = |tag: u64| match v {
            Cbor::Tag(t, x) if *t == tag => Some(&**x),
            Cbor::Tag(..) => None,
            x => Some(x),
        };
        match ty.base {
            LeafType::Leafref => {
                let Some(names) = leafref_names(ty, leaf) else {
                    return fail();
                };
                match self.find_names(&names).map(|n| &n.kind) {
                    Some(SKind::Leaf { ty: t, .. } | SKind::LeafList { ty: t, .. }) => {
                        self.val_from_cbor(t, v, &names, in_union, depth + 1, at)
                    }
                    _ => fail(),
                }
            }
            LeafType::Union => {
                let env = super::data::Env {
                    set: self,
                    leaf: leaf.to_vec(),
                };
                for m in &ty.union {
                    if let Ok(j) = self.val_from_cbor(m, v, leaf, true, depth + 1, at) {
                        if self
                            .text_from_json(m, &j, leaf, depth + 1)
                            .is_some_and(|t| m.check(&t, &env).is_ok())
                        {
                            return Ok(j);
                        }
                    }
                }
                fail()
            }
            LeafType::Int8
            | LeafType::Int16
            | LeafType::Int32
            | LeafType::Uint8
            | LeafType::Uint16
            | LeafType::Uint32 => match v {
                Cbor::Int(n) => i64::try_from(*n)
                    .map(J::from)
                    .or_else(|_| u64::try_from(*n).map(J::from))
                    .or_else(|_| fail()),
                _ => fail(),
            },
            LeafType::Int64 | LeafType::Uint64 => match v {
                Cbor::Int(n) => Ok(J::String(n.to_string())),
                _ => fail(),
            },
            LeafType::Decimal64 => dec_from_cbor(v).map(J::String).map_or_else(fail, Ok),
            LeafType::Boolean => match v {
                Cbor::Bool(b) => Ok(J::Bool(*b)),
                _ => fail(),
            },
            LeafType::Empty => match v {
                Cbor::Null => Ok(J::Array(vec![J::Null])),
                _ => fail(),
            },
            LeafType::Binary => match v {
                Cbor::Bytes(b) => Ok(J::String(b64_encode(b))),
                _ => fail(),
            },
            LeafType::Enumeration => match v {
                Cbor::Int(n) => ty
                    .enum_values
                    .iter()
                    .position(|x| *x as i128 == *n)
                    .and_then(|i| ty.enums.as_ref()?.get(i))
                    .map(|s| J::String(s.clone()))
                    .map_or_else(fail, Ok),
                Cbor::Tag(44, x) => match &**x {
                    Cbor::Text(t) if in_union => Ok(J::String(t.clone())),
                    _ => fail(),
                },
                _ => fail(),
            },
            LeafType::Bits => match v {
                Cbor::Tag(43, x) => match &**x {
                    Cbor::Text(t) if in_union => Ok(J::String(t.clone())),
                    _ => fail(),
                },
                Cbor::Tag(..) => fail(),
                _ => {
                    let Some(ps) = bits_from_cbor(v) else {
                        return fail();
                    };
                    let names = ty.bits.clone().unwrap_or_default();
                    let mut set = Vec::new();
                    for (n, p) in names.iter().zip(&ty.bit_positions) {
                        if ps.contains(p) {
                            set.push((*p, n.clone()));
                        }
                    }
                    if set.len() != ps.len() {
                        return fail();
                    }
                    set.sort();
                    Ok(J::String(
                        set.into_iter()
                            .map(|(_, n)| n)
                            .collect::<Vec<_>>()
                            .join(" "),
                    ))
                }
            },
            LeafType::Identityref | LeafType::InstanceIdentifier => {
                let tag = if ty.base == LeafType::Identityref {
                    45
                } else {
                    46
                };
                match inner(tag) {
                    Some(Cbor::Text(t)) => Ok(J::String(t.clone())),
                    Some(Cbor::Int(_)) => bad(format!(
                        "{at}: SIDs are not supported (they need .sid files, RFC 9595)"
                    )),
                    _ => fail(),
                }
            }
            _ => match v {
                Cbor::Text(t) => Ok(J::String(t.clone())),
                _ => fail(),
            },
        }
    }
}

fn key_name(k: &Cbor) -> Result<String> {
    match k {
        Cbor::Text(t) => Ok(t.clone()),
        Cbor::Int(_) | Cbor::Tag(47, _) => {
            bad("a SID as a map key is not supported (SIDs need .sid files, RFC 9595); use names")
        }
        _ => bad("a map key must be a text string (RFC 9254 §3.3)"),
    }
}

/// The path of a list entry, with its key values when all are known.
fn entry_at(l: &SNode, at: &Path, get: impl Fn(&str) -> Option<String>) -> Path {
    if let SKind::List { keys, .. } = &l.kind {
        let kv: Option<Vec<(String, String)>> = keys
            .iter()
            .map(|k| get(k).map(|v| (k.clone(), v)))
            .collect();
        if let Some(kv) = kv {
            return at.join(Seg::Keys(kv));
        }
    }
    at.clone()
}

fn scalar_text_j(v: &J) -> Option<String> {
    match v {
        J::String(s) => Some(s.clone()),
        J::Number(n) => Some(n.to_string()),
        J::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn key_text_j(o: &Map<String, J>, module: &str, k: &str) -> Option<String> {
    o.get(k)
        .or_else(|| o.get(&format!("{module}:{k}")))
        .and_then(scalar_text_j)
}

fn key_text_c(m: &[(Cbor, Cbor)], module: &str, k: &str) -> Option<String> {
    let q = format!("{module}:{k}");
    m.iter().find_map(|(n, v)| match (n, v) {
        (Cbor::Text(n), Cbor::Text(t)) if n == k || *n == q => Some(t.clone()),
        (Cbor::Text(n), Cbor::Int(i)) if n == k || *n == q => Some(i.to_string()),
        (Cbor::Text(n), Cbor::Bool(b)) if n == k || *n == q => Some(b.to_string()),
        _ => None,
    })
}

/// `anydata` and unknown kinds: the JSON value as a plain CBOR item.
fn generic_to_cbor(v: &J) -> Cbor {
    match v {
        J::Null => Cbor::Null,
        J::Bool(b) => Cbor::Bool(*b),
        J::Number(n) => n
            .as_i64()
            .map(|i| Cbor::Int(i as i128))
            .or_else(|| n.as_u64().map(|u| Cbor::Int(u as i128)))
            .unwrap_or_else(|| Cbor::Float(n.as_f64().unwrap_or(0.0))),
        J::String(s) => Cbor::Text(s.clone()),
        J::Array(a) => Cbor::Array(a.iter().map(generic_to_cbor).collect()),
        J::Object(o) => Cbor::Map(
            o.iter()
                .map(|(k, v)| (Cbor::Text(k.clone()), generic_to_cbor(v)))
                .collect(),
        ),
    }
}

fn generic_from_cbor(c: &Cbor) -> Result<J> {
    Ok(match c {
        Cbor::Null => J::Null,
        Cbor::Bool(b) => J::Bool(*b),
        Cbor::Int(n) => i64::try_from(*n)
            .map(J::from)
            .or_else(|_| u64::try_from(*n).map(J::from))
            .or_else(|_| bad("integer out of range"))?,
        Cbor::Float(f) => serde_json::Number::from_f64(*f).map_or(J::Null, J::Number),
        Cbor::Text(t) => J::String(t.clone()),
        Cbor::Bytes(b) => J::String(b64_encode(b)),
        Cbor::Array(a) => J::Array(a.iter().map(generic_from_cbor).collect::<Result<_>>()?),
        Cbor::Map(m) => {
            let mut o = Map::new();
            for (k, v) in m {
                o.insert(key_name(k)?, generic_from_cbor(v)?);
            }
            J::Object(o)
        }
        Cbor::Tag(_, x) => generic_from_cbor(x)?,
    })
}
