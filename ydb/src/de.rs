//! serde support: typed reads and writes.
//!
//! Scalars are stored as text, so deserialization parses them on demand:
//! a field of type `u16` reads `"8080"` as 8080, `bool` accepts
//! `true/false/yes/no/on/off`, and `Option<T>` maps a null scalar to `None`.

use std::fmt;

use serde::de::{
    self, DeserializeOwned, DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor,
};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::node::{Node, Value};

/// Convert a node into a typed value.
pub fn from_node<'de, T: Deserialize<'de>>(node: &'de Node) -> Result<T> {
    T::deserialize(NodeDe(node)).map_err(|e| Error::Deserialize(e.0))
}

/// Convert a typed value into a node. Numbers and booleans become their text.
pub fn to_node<T: Serialize + ?Sized>(value: &T) -> Result<Node> {
    let j = serde_json::to_value(value).map_err(|e| Error::Serialize(e.to_string()))?;
    Ok(Node::from_json(&j))
}

/// Parse a YAML document straight into a typed value.
pub fn from_yaml<T: DeserializeOwned>(yaml: &str) -> Result<T> {
    let n = Node::from_yaml(yaml)?;
    from_node(&n)
}

/// Serialize a typed value as a YAML document.
pub fn to_yaml<T: Serialize + ?Sized>(value: &T) -> Result<String> {
    Ok(to_node(value)?.to_yaml())
}

#[derive(Debug)]
pub struct DeError(String);

impl fmt::Display for DeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for DeError {}
impl de::Error for DeError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        DeError(msg.to_string())
    }
}

type R<T> = std::result::Result<T, DeError>;

pub(crate) fn is_null(s: &str) -> bool {
    matches!(s, "" | "~" | "null" | "Null" | "NULL")
}

fn parse_bool(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "y" => Some(true),
        "false" | "no" | "off" | "n" => Some(false),
        _ => None,
    }
}

fn parse_int(s: &str) -> Option<i128> {
    let t = s.trim().replace('_', "");
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b.to_owned()),
        None => (false, t.strip_prefix('+').unwrap_or(&t).to_owned()),
    };
    let v = if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        i128::from_str_radix(h, 16).ok()?
    } else if let Some(o) = body.strip_prefix("0o") {
        i128::from_str_radix(o, 8).ok()?
    } else if let Some(b) = body.strip_prefix("0b") {
        i128::from_str_radix(b, 2).ok()?
    } else {
        if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        body.parse().ok()?
    };
    Some(if neg { -v } else { v })
}

fn parse_float(s: &str) -> Option<f64> {
    match s.trim() {
        ".inf" | ".Inf" | "+.inf" => Some(f64::INFINITY),
        "-.inf" | "-.Inf" => Some(f64::NEG_INFINITY),
        ".nan" | ".NaN" => Some(f64::NAN),
        t if t.bytes().any(|b| b.is_ascii_digit()) => t.replace('_', "").parse().ok(),
        _ => None,
    }
}

/// Deserializer for a scalar string (a node value or a mapping key).
struct ScalarDe<'de> {
    s: &'de str,
    tag: Option<&'de str>,
}

impl ScalarDe<'_> {
    fn int<T: TryFrom<i128>>(&self, ty: &str) -> R<T> {
        parse_int(self.s)
            .and_then(|v| T::try_from(v).ok())
            .ok_or_else(|| DeError(format!("`{}` is not a valid {ty}", self.s)))
    }
    fn float(&self) -> R<f64> {
        parse_float(self.s).ok_or_else(|| DeError(format!("`{}` is not a number", self.s)))
    }
}

macro_rules! int_methods {
    ($($m:ident $v:ident $t:ty),*) => {$(
        fn $m<V: Visitor<'de>>(self, v: V) -> R<V::Value> { v.$v(self.int::<$t>(stringify!($t))?) }
    )*};
}

impl<'de> de::Deserializer<'de> for ScalarDe<'de> {
    type Error = DeError;

    fn deserialize_any<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        if self.tag == Some("!!str") {
            return v.visit_borrowed_str(self.s);
        }
        if self.s.is_empty() {
            return v.visit_unit();
        }
        if let Some(b) = matches!(self.s, "true" | "false").then(|| self.s == "true") {
            return v.visit_bool(b);
        }
        if let Some(i) = parse_int(self.s) {
            if let Ok(i) = i64::try_from(i) {
                return v.visit_i64(i);
            }
            if let Ok(u) = u64::try_from(i) {
                return v.visit_u64(u);
            }
        }
        if self.s.contains('.') || self.s.contains('e') || self.s.contains('E') {
            if let Ok(f) = self.s.parse::<f64>() {
                return v.visit_f64(f);
            }
        }
        v.visit_borrowed_str(self.s)
    }

    fn deserialize_bool<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_bool(
            parse_bool(self.s).ok_or_else(|| DeError(format!("`{}` is not a boolean", self.s)))?,
        )
    }

    int_methods!(
        deserialize_i8 visit_i8 i8, deserialize_i16 visit_i16 i16, deserialize_i32 visit_i32 i32,
        deserialize_i64 visit_i64 i64, deserialize_i128 visit_i128 i128,
        deserialize_u8 visit_u8 u8, deserialize_u16 visit_u16 u16, deserialize_u32 visit_u32 u32,
        deserialize_u64 visit_u64 u64, deserialize_u128 visit_u128 u128
    );

    fn deserialize_f32<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_f32(self.float()? as f32)
    }
    fn deserialize_f64<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_f64(self.float()?)
    }
    fn deserialize_char<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        let mut it = self.s.chars();
        match (it.next(), it.next()) {
            (Some(c), None) => v.visit_char(c),
            _ => Err(DeError(format!("`{}` is not a single character", self.s))),
        }
    }
    fn deserialize_str<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_borrowed_str(self.s)
    }
    fn deserialize_string<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_borrowed_str(self.s)
    }
    fn deserialize_identifier<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_borrowed_str(self.s)
    }
    fn deserialize_bytes<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_borrowed_bytes(self.s.as_bytes())
    }
    fn deserialize_byte_buf<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_borrowed_bytes(self.s.as_bytes())
    }
    fn deserialize_option<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        if is_null(self.s) && self.tag.is_none() {
            v.visit_none()
        } else {
            v.visit_some(self)
        }
    }
    fn deserialize_unit<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        if is_null(self.s) {
            v.visit_unit()
        } else {
            Err(DeError(format!("expected null, found `{}`", self.s)))
        }
    }
    fn deserialize_unit_struct<V: Visitor<'de>>(self, _: &'static str, v: V) -> R<V::Value> {
        self.deserialize_unit(v)
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _: &'static str, v: V) -> R<V::Value> {
        v.visit_newtype_struct(self)
    }
    fn deserialize_seq<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        if self.s.is_empty() {
            v.visit_seq(Items(Vec::new().into_iter()))
        } else {
            Err(DeError(format!("expected a sequence, found `{}`", self.s)))
        }
    }
    fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, v: V) -> R<V::Value> {
        self.deserialize_seq(v)
    }
    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: usize,
        v: V,
    ) -> R<V::Value> {
        self.deserialize_seq(v)
    }
    fn deserialize_map<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        if self.s.is_empty() {
            v.visit_map(Entries {
                it: Vec::new().into_iter(),
                value: None,
            })
        } else {
            Err(DeError(format!("expected a mapping, found `{}`", self.s)))
        }
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        v: V,
    ) -> R<V::Value> {
        self.deserialize_map(v)
    }
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        v: V,
    ) -> R<V::Value> {
        v.visit_enum(self.s.into_deserializer())
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_unit()
    }
}

struct NodeDe<'de>(&'de Node);

struct Items<'de>(std::vec::IntoIter<&'de Node>);

impl<'de> SeqAccess<'de> for Items<'de> {
    type Error = DeError;
    fn next_element_seed<T: DeserializeSeed<'de>>(&mut self, seed: T) -> R<Option<T::Value>> {
        self.0
            .next()
            .map(|n| seed.deserialize(NodeDe(n)))
            .transpose()
    }
    fn size_hint(&self) -> Option<usize> {
        Some(self.0.len())
    }
}

struct Entries<'de> {
    it: std::vec::IntoIter<(&'de str, &'de Node)>,
    value: Option<&'de Node>,
}

impl<'de> MapAccess<'de> for Entries<'de> {
    type Error = DeError;
    fn next_key_seed<K: DeserializeSeed<'de>>(&mut self, seed: K) -> R<Option<K::Value>> {
        match self.it.next() {
            Some((k, v)) => {
                self.value = Some(v);
                seed.deserialize(ScalarDe { s: k, tag: None }).map(Some)
            }
            None => Ok(None),
        }
    }
    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> R<V::Value> {
        seed.deserialize(NodeDe(self.value.take().expect("value before key")))
    }
    fn size_hint(&self) -> Option<usize> {
        Some(self.it.len())
    }
}

fn entries(n: &Node) -> Vec<(&str, &Node)> {
    match &n.value {
        Value::Map(m) => m.iter().map(|(k, v)| (k.as_str(), v)).collect(),
        Value::OMap(m) => m.iter().map(|(k, v)| (k.as_str(), v)).collect(),
        _ => Vec::new(),
    }
}

macro_rules! scalar_only {
    ($($m:ident),*) => {$(
        fn $m<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
            match &self.0.value {
                Value::Scalar(s) => ScalarDe { s, tag: self.0.tag.as_deref() }.$m(v),
                _ => self.deserialize_any(v),
            }
        }
    )*};
}

impl<'de> de::Deserializer<'de> for NodeDe<'de> {
    type Error = DeError;

    fn deserialize_any<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        match &self.0.value {
            Value::Scalar(s) => ScalarDe {
                s,
                tag: self.0.tag.as_deref(),
            }
            .deserialize_any(v),
            // A YANG list reads as a sequence of its entries.
            Value::Map(_) | Value::OMap(_) if crate::yang::list_keys(self.0).is_some() => v
                .visit_seq(Items(
                    self.0
                        .children()
                        .map(|(_, n)| n)
                        .collect::<Vec<_>>()
                        .into_iter(),
                )),
            Value::Map(_) | Value::OMap(_) => v.visit_map(Entries {
                it: entries(self.0).into_iter(),
                value: None,
            }),
            Value::Seq(q) => v.visit_seq(Items(q.iter().collect::<Vec<_>>().into_iter())),
        }
    }

    scalar_only!(
        deserialize_bool,
        deserialize_i8,
        deserialize_i16,
        deserialize_i32,
        deserialize_i64,
        deserialize_i128,
        deserialize_u8,
        deserialize_u16,
        deserialize_u32,
        deserialize_u64,
        deserialize_u128,
        deserialize_f32,
        deserialize_f64,
        deserialize_char,
        deserialize_str,
        deserialize_string,
        deserialize_bytes,
        deserialize_byte_buf,
        deserialize_unit,
        deserialize_identifier
    );

    fn deserialize_option<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        match &self.0.value {
            Value::Scalar(s) => ScalarDe {
                s,
                tag: self.0.tag.as_deref(),
            }
            .deserialize_option(v),
            _ => v.visit_some(self),
        }
    }
    fn deserialize_unit_struct<V: Visitor<'de>>(self, _: &'static str, v: V) -> R<V::Value> {
        self.deserialize_unit(v)
    }
    fn deserialize_newtype_struct<V: Visitor<'de>>(self, _: &'static str, v: V) -> R<V::Value> {
        v.visit_newtype_struct(self)
    }
    fn deserialize_seq<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        match &self.0.value {
            Value::Scalar(s) => ScalarDe { s, tag: None }.deserialize_seq(v),
            Value::Seq(q) => v.visit_seq(Items(q.iter().collect::<Vec<_>>().into_iter())),
            Value::Map(_) | Value::OMap(_) if crate::yang::list_keys(self.0).is_some() => v
                .visit_seq(Items(
                    self.0
                        .children()
                        .map(|(_, n)| n)
                        .collect::<Vec<_>>()
                        .into_iter(),
                )),
            // A set (or any mapping) read as a list gives its keys.
            Value::Map(_) | Value::OMap(_) => {
                let keys: Vec<&str> = entries(self.0).into_iter().map(|(k, _)| k).collect();
                v.visit_seq(de::value::SeqDeserializer::new(keys.into_iter()))
            }
        }
    }
    fn deserialize_tuple<V: Visitor<'de>>(self, _: usize, v: V) -> R<V::Value> {
        self.deserialize_seq(v)
    }
    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: usize,
        v: V,
    ) -> R<V::Value> {
        self.deserialize_seq(v)
    }
    fn deserialize_map<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        match &self.0.value {
            Value::Scalar(s) => ScalarDe { s, tag: None }.deserialize_map(v),
            _ => self.deserialize_any(v),
        }
    }
    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        v: V,
    ) -> R<V::Value> {
        self.deserialize_map(v)
    }
    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _: &'static str,
        _: &'static [&'static str],
        v: V,
    ) -> R<V::Value> {
        match &self.0.value {
            Value::Scalar(s) => v.visit_enum(s.as_str().into_deserializer()),
            Value::Map(_) | Value::OMap(_) if self.0.len() == 1 => {
                let (k, val) = entries(self.0).remove(0);
                v.visit_enum(Variant { key: k, value: val })
            }
            _ => Err(DeError(
                "expected a string or a single-key mapping for an enum".into(),
            )),
        }
    }
    fn deserialize_ignored_any<V: Visitor<'de>>(self, v: V) -> R<V::Value> {
        v.visit_unit()
    }
}

struct Variant<'de> {
    key: &'de str,
    value: &'de Node,
}

impl<'de> de::EnumAccess<'de> for Variant<'de> {
    type Error = DeError;
    type Variant = NodeDe<'de>;
    fn variant_seed<S: DeserializeSeed<'de>>(self, seed: S) -> R<(S::Value, Self::Variant)> {
        let k = seed.deserialize(ScalarDe {
            s: self.key,
            tag: None,
        })?;
        Ok((k, NodeDe(self.value)))
    }
}

impl<'de> de::VariantAccess<'de> for NodeDe<'de> {
    type Error = DeError;
    fn unit_variant(self) -> R<()> {
        Ok(())
    }
    fn newtype_variant_seed<T: DeserializeSeed<'de>>(self, seed: T) -> R<T::Value> {
        seed.deserialize(self)
    }
    fn tuple_variant<V: Visitor<'de>>(self, _: usize, v: V) -> R<V::Value> {
        de::Deserializer::deserialize_seq(self, v)
    }
    fn struct_variant<V: Visitor<'de>>(self, _: &'static [&'static str], v: V) -> R<V::Value> {
        de::Deserializer::deserialize_map(self, v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, HashMap};

    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    #[serde(rename_all = "kebab-case")]
    struct Fan {
        admin: bool,
        config_speed: u32,
        current_speed: Option<u32>,
        label: String,
    }

    #[derive(Debug, Deserialize, Serialize, PartialEq)]
    #[serde(rename_all = "lowercase")]
    enum Mode {
        Auto,
        Manual { speed: u16 },
    }

    #[test]
    fn typed_round_trip() {
        let n = Node::from_yaml("admin: yes\nconfig-speed: 0x64\ncurrent-speed:\nlabel: 007\n")
            .unwrap();
        let f: Fan = from_node(&n).unwrap();
        assert_eq!(
            f,
            Fan {
                admin: true,
                config_speed: 100,
                current_speed: None,
                label: "007".into()
            }
        );
        let back = to_node(&f).unwrap();
        assert_eq!(back.at("/config-speed").unwrap().as_str(), Some("100"));
        assert_eq!(from_node::<Fan>(&back).unwrap(), f);
    }

    #[test]
    fn containers_and_enums() {
        let n = Node::from_yaml(
            "a: [1, 2, 3]\nb: {x: 1.5}\nm: auto\nn: {manual: {speed: 7}}\ns: !!set {p, q}\n",
        )
        .unwrap();
        let a: Vec<u8> = from_node(n.at("/a").unwrap()).unwrap();
        assert_eq!(a, [1, 2, 3]);
        let b: HashMap<String, f64> = from_node(n.at("/b").unwrap()).unwrap();
        assert_eq!(b["x"], 1.5);
        assert_eq!(from_node::<Mode>(n.at("/m").unwrap()).unwrap(), Mode::Auto);
        assert_eq!(
            from_node::<Mode>(n.at("/n").unwrap()).unwrap(),
            Mode::Manual { speed: 7 }
        );
        let s: Vec<String> = from_node(n.at("/s").unwrap()).unwrap();
        assert_eq!(s, ["p", "q"]);
        let any: serde_json::Value = from_node(&n).unwrap();
        assert_eq!(any["a"][0], 1);
        assert!(from_node::<u8>(n.at("/b/x").unwrap()).is_err());
        let keys: BTreeMap<u16, String> = from_yaml("1: a\n20: b\n").unwrap();
        assert_eq!(keys[&20], "b");
    }
}
