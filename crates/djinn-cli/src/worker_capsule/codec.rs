//! The shared v1 byte profile. Never deserialize authority-bearing JSON first with
//! serde_json::Value: that would discard duplicate keys and numeric spellings.
use serde::de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fmt;

use super::{Error, Result};
pub const MAX_REQUEST: usize = 1 << 20;
pub const SAFE_UINT: u64 = 9_007_199_254_740_991;

pub fn parse(bytes: &[u8]) -> Result<Value> {
    parse_bounded(bytes, MAX_REQUEST)
}

pub fn parse_bounded(bytes: &[u8], limit: usize) -> Result<Value> {
    if bytes.len() > limit {
        return Err(Error::Invalid("document_limit"));
    }
    std::str::from_utf8(bytes).map_err(|_| Error::Invalid("invalid_unicode"))?;
    // serde accepts -0 as a float. Check number *tokens*, outside strings, before
    // invoking it. No floating point conversion, normalization or exponent paths.
    let (mut quoted, mut escaped) = (false, false);
    for &b in bytes {
        if quoted {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
            }
        } else if b == b'"' {
            quoted = true;
        } else if b == b'-' {
            return Err(Error::Invalid("unsigned_integer_required"));
        } else if b == b'.' || b == b'e' || b == b'E' {
            // 'e' also occurs in true/false: the actual number visitor rejects
            // floats/exponents below. Only '.' is unambiguous here.
            if b == b'.' {
                return Err(Error::Invalid("integer_required"));
            }
        }
    }
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let value = Seed(0)
        .deserialize(&mut de)
        .map_err(|_| Error::Invalid("strict_json"))?;
    de.end().map_err(|_| Error::Invalid("trailing_data"))?;
    Ok(value)
}

struct Seed(usize);
impl<'de> DeserializeSeed<'de> for Seed {
    type Value = Value;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> std::result::Result<Value, D::Error> {
        if self.0 > 16 {
            return Err(de::Error::custom("depth_limit"));
        }
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for Seed {
    type Value = Value;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("strict v1 JSON")
    }
    fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_unit<E: de::Error>(self) -> std::result::Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Value, E> {
        if v > SAFE_UINT {
            return Err(E::custom("integer_range"));
        }
        Ok(v.into())
    }
    fn visit_i64<E: de::Error>(self, _: i64) -> std::result::Result<Value, E> {
        Err(E::custom("unsigned_integer_required"))
    }
    fn visit_f64<E: de::Error>(self, _: f64) -> std::result::Result<Value, E> {
        Err(E::custom("integer_required"))
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> std::result::Result<Value, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = a.next_element_seed(Seed(self.0 + 1))? {
            out.push(v);
        }
        Ok(Value::Array(out))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> std::result::Result<Value, A::Error> {
        let mut out = serde_json::Map::new();
        while let Some(k) = a.next_key::<String>()? {
            if !k.is_ascii() {
                return Err(de::Error::custom("ascii_schema_key_required"));
            }
            if out.contains_key(&k) {
                return Err(de::Error::custom("duplicate_key"));
            }
            out.insert(k, a.next_value_seed(Seed(self.0 + 1))?);
        }
        Ok(Value::Object(out))
    }
}

pub fn canonical(v: &Value) -> Vec<u8> {
    fn emit(v: &Value, out: &mut Vec<u8>) {
        match v {
            Value::Object(m) => {
                out.push(b'{');
                let mut keys: Vec<_> = m.keys().collect();
                keys.sort();
                for (i, k) in keys.into_iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    out.extend(serde_json::to_vec(k).expect("string"));
                    out.push(b':');
                    emit(&m[k], out);
                }
                out.push(b'}');
            }
            Value::Array(a) => {
                out.push(b'[');
                for (i, v) in a.iter().enumerate() {
                    if i > 0 {
                        out.push(b',');
                    }
                    emit(v, out);
                }
                out.push(b']');
            }
            _ => out.extend(serde_json::to_vec(v).expect("JSON value")),
        }
    }
    let mut out = Vec::new();
    emit(v, &mut out);
    out
}
pub fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub fn hash(kind: &str, v: &Value) -> String {
    let mut bytes = format!("coven-djinn-pilot.v1/{kind}\n").into_bytes();
    bytes.extend(canonical(v));
    sha(&bytes)
}
