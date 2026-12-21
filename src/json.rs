//! Strict parsing, and the canonical encoding of section 4.
use crate::error::fail;
use anyhow::Result;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fmt;

pub type Object = Map<String, Value>;

/// Rejects repeated members, which `Value` would silently overwrite.
struct Strict(Value);

impl<'de> Deserialize<'de> for Strict {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Read;
        impl<'de> Visitor<'de> for Read {
            type Value = Value;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("JSON")
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_string<E>(self, v: String) -> Result<Value, E> {
                Ok(v.into())
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut items = Vec::new();
                while let Some(Strict(v)) = a.next_element()? {
                    items.push(v)
                }
                Ok(Value::Array(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Value, A::Error> {
                let mut map = Map::new();
                while let Some(name) = a.next_key::<String>()? {
                    if map.contains_key(&name) {
                        return Err(de::Error::custom(format!("repeated member {name:?}")));
                    }
                    let Strict(v) = a.next_value()?;
                    map.insert(name, v);
                }
                Ok(Value::Object(map))
            }
        }
        d.deserialize_any(Read).map(Strict)
    }
}

/// Parse JSON, rejecting repeated members.
pub fn parse(data: &[u8]) -> Result<Value> {
    match serde_json::from_slice::<Strict>(data) {
        Ok(Strict(value)) => Ok(value),
        Err(error) => fail!(Invalid, "Unreadable JSON: {error}"),
    }
}

/// The canonical bytes of a value. `serde_json` already sorts members by code
/// point, escapes the minimum and writes shortest digits, as section 4 asks.
pub fn canonical(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("a JSON value always encodes")
}

pub fn digest(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        text.push(DIGITS[(b >> 4) as usize] as char);
        text.push(DIGITS[(b & 15) as usize] as char);
    }
    text
}

/// True for lowercase hexadecimal of exactly this length.
pub fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}
pub fn is_hash(text: &str) -> bool {
    is_hex(text, 64)
}

/// A random nonzero 64-bit identity, written as 16 hexadecimal digits.
pub fn new_id() -> String {
    loop {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes).expect("system randomness");
        if bytes != [0; 8] {
            return hex(&bytes);
        }
    }
}

/// An identity derived from text, for results that must be repeatable.
pub fn derived_id(text: &str) -> String {
    let id = hex(&Sha256::digest(text)[..8]);
    if id == "0000000000000000" { "0000000000000001".into() } else { id }
}

// Accessors for values whose shape the schema has already checked.

pub fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or_default()
}
pub fn number(value: &Value, name: &str) -> f64 {
    value.get(name).and_then(Value::as_f64).unwrap_or_default()
}
pub fn list<'a>(value: &'a Value, name: &str) -> &'a [Value] {
    value.get(name).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}
/// The strings of an array member, usually hashes.
pub fn strings<'a>(value: &'a Value, name: &str) -> impl DoubleEndedIterator<Item = &'a str> {
    list(value, name).iter().filter_map(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_members_are_rejected() {
        assert!(parse(br#"{"a":1,"a":2}"#).is_err());
        assert!(parse(br#"[{"a":{"b":1,"b":1}}]"#).is_err());
        assert!(parse(b"[NaN]").is_err());
        assert_eq!(canonical(&parse(br#"{"b":1,"a":2.50}"#).unwrap()), br#"{"a":2.5,"b":1}"#);
    }
}
