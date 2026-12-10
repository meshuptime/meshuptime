//! SQLite values in Corrosion's JSON encoding (corro-api-types `SqliteValue`/`SqliteParam`).
//!
//! On the wire an array of integers 0-255 *is a BLOB*, so text must never be sent as an
//! array and JSON documents are sent as text.

use serde::de::{self, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;

#[derive(Clone, Debug, PartialEq)]
pub enum SqlValue {
    Null,
    Integer(i64),
    /// Non-finite values serialize as `null` (SQLite has no NaN).
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValue {
    pub fn type_name(&self) -> &'static str {
        match self {
            SqlValue::Null => "null",
            SqlValue::Integer(_) => "integer",
            SqlValue::Real(_) => "real",
            SqlValue::Text(_) => "text",
            SqlValue::Blob(_) => "blob",
        }
    }
}

impl Serialize for SqlValue {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            SqlValue::Null => s.serialize_unit(),
            SqlValue::Integer(i) => s.serialize_i64(*i),
            SqlValue::Real(f) if f.is_finite() => s.serialize_f64(*f),
            SqlValue::Real(_) => s.serialize_unit(),
            SqlValue::Text(t) => s.serialize_str(t),
            SqlValue::Blob(b) => s.collect_seq(b.iter()),
        }
    }
}

struct SqlValueVisitor;

impl<'de> Visitor<'de> for SqlValueVisitor {
    type Value = SqlValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("null, an integer, a float, a string, or an array of bytes")
    }

    fn visit_unit<E: de::Error>(self) -> Result<SqlValue, E> {
        Ok(SqlValue::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<SqlValue, E> {
        Ok(SqlValue::Null)
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<SqlValue, E> {
        Ok(SqlValue::Integer(v))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<SqlValue, E> {
        i64::try_from(v)
            .map(SqlValue::Integer)
            .map_err(|_| E::custom(format!("integer {v} exceeds i64")))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<SqlValue, E> {
        Ok(SqlValue::Real(v))
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<SqlValue, E> {
        Ok(SqlValue::Text(v.to_string()))
    }

    fn visit_string<E: de::Error>(self, v: String) -> Result<SqlValue, E> {
        Ok(SqlValue::Text(v))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<SqlValue, A::Error> {
        let mut bytes = Vec::with_capacity(seq.size_hint().unwrap_or(0));
        while let Some(b) = seq.next_element::<u8>()? {
            bytes.push(b);
        }
        Ok(SqlValue::Blob(bytes))
    }
}

impl<'de> Deserialize<'de> for SqlValue {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<SqlValue, D::Error> {
        d.deserialize_any(SqlValueVisitor)
    }
}

impl From<i64> for SqlValue {
    fn from(v: i64) -> Self {
        SqlValue::Integer(v)
    }
}

impl From<i32> for SqlValue {
    fn from(v: i32) -> Self {
        SqlValue::Integer(i64::from(v))
    }
}

impl From<u32> for SqlValue {
    fn from(v: u32) -> Self {
        SqlValue::Integer(i64::from(v))
    }
}

impl From<u16> for SqlValue {
    fn from(v: u16) -> Self {
        SqlValue::Integer(i64::from(v))
    }
}

impl From<bool> for SqlValue {
    fn from(v: bool) -> Self {
        SqlValue::Integer(i64::from(v))
    }
}

impl From<f64> for SqlValue {
    fn from(v: f64) -> Self {
        SqlValue::Real(v)
    }
}

impl From<&str> for SqlValue {
    fn from(v: &str) -> Self {
        SqlValue::Text(v.to_string())
    }
}

impl From<String> for SqlValue {
    fn from(v: String) -> Self {
        SqlValue::Text(v)
    }
}

impl<T: Into<SqlValue>> From<Option<T>> for SqlValue {
    fn from(v: Option<T>) -> Self {
        v.map_or(SqlValue::Null, Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_encode_for_corrosion() {
        let enc = |v: SqlValue| serde_json::to_string(&v).unwrap();
        assert_eq!(enc(SqlValue::Null), "null");
        assert_eq!(enc(SqlValue::Integer(-7)), "-7");
        assert_eq!(enc(SqlValue::Real(1.0)), "1.0");
        assert_eq!(enc(SqlValue::from(true)), "1");
        assert_eq!(enc(SqlValue::from("it's")), "\"it's\"");
        assert_eq!(enc(SqlValue::Blob(vec![1, 2])), "[1,2]");
        assert_eq!(enc(SqlValue::from(None::<i64>)), "null");
        assert_eq!(enc(SqlValue::from(Some(5u32))), "5");
    }

    #[test]
    fn values_decode_int_vs_real_and_reject_objects() {
        let dec = |s: &str| serde_json::from_str::<SqlValue>(s);
        assert_eq!(dec("3").unwrap(), SqlValue::Integer(3));
        assert_eq!(dec("-3").unwrap(), SqlValue::Integer(-3));
        assert_eq!(
            dec("9223372036854775807").unwrap(),
            SqlValue::Integer(i64::MAX)
        );
        assert_eq!(dec("3.0").unwrap(), SqlValue::Real(3.0));
        assert_eq!(dec("1e3").unwrap(), SqlValue::Real(1000.0));
        assert_eq!(dec("\"x\"").unwrap(), SqlValue::Text("x".into()));
        assert_eq!(dec("null").unwrap(), SqlValue::Null);
        assert_eq!(dec("[0,255]").unwrap(), SqlValue::Blob(vec![0, 255]));
        assert!(dec("{}").is_err());
        assert!(dec("true").is_err());
        assert!(dec("[256]").is_err());
        assert!(dec("18446744073709551615").is_err(), "beyond i64");
    }
}
