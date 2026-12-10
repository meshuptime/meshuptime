//! Typed access to query result rows.

use crate::value::SqlValue;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    columns: Arc<[String]>,
    values: Vec<SqlValue>,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum DecodeError {
    #[error("no column named {0:?}")]
    MissingColumn(String),
    #[error("column {column:?}: expected {expected}, got {got}")]
    Type {
        column: String,
        expected: &'static str,
        got: &'static str,
    },
    #[error("column {column:?}: {message}")]
    Invalid { column: String, message: String },
}

/// Why a value could not be converted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FromSqlError {
    pub expected: &'static str,
}

pub trait FromSql: Sized {
    fn from_sql(value: &SqlValue) -> Result<Self, FromSqlError>;
}

pub trait FromRow: Sized {
    fn from_row(row: &Row) -> Result<Self, DecodeError>;
}

impl Row {
    pub fn new(columns: Arc<[String]>, values: Vec<SqlValue>) -> Self {
        Row { columns, values }
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    pub fn values(&self) -> &[SqlValue] {
        &self.values
    }

    pub fn value(&self, name: &str) -> Result<&SqlValue, DecodeError> {
        self.columns
            .iter()
            .position(|c| c == name)
            .and_then(|i| self.values.get(i))
            .ok_or_else(|| DecodeError::MissingColumn(name.to_string()))
    }

    pub fn get<T: FromSql>(&self, name: &str) -> Result<T, DecodeError> {
        let value = self.value(name)?;
        T::from_sql(value).map_err(|e| DecodeError::Type {
            column: name.to_string(),
            expected: e.expected,
            got: value.type_name(),
        })
    }
}

impl FromSql for i64 {
    fn from_sql(v: &SqlValue) -> Result<Self, FromSqlError> {
        match v {
            SqlValue::Integer(i) => Ok(*i),
            _ => Err(FromSqlError {
                expected: "integer",
            }),
        }
    }
}

impl FromSql for u32 {
    fn from_sql(v: &SqlValue) -> Result<Self, FromSqlError> {
        match v {
            SqlValue::Integer(i) => u32::try_from(*i).map_err(|_| FromSqlError {
                expected: "integer in u32 range",
            }),
            _ => Err(FromSqlError {
                expected: "integer",
            }),
        }
    }
}

impl FromSql for u64 {
    fn from_sql(v: &SqlValue) -> Result<Self, FromSqlError> {
        match v {
            SqlValue::Integer(i) => u64::try_from(*i).map_err(|_| FromSqlError {
                expected: "non-negative integer",
            }),
            _ => Err(FromSqlError {
                expected: "integer",
            }),
        }
    }
}

impl FromSql for bool {
    fn from_sql(v: &SqlValue) -> Result<Self, FromSqlError> {
        match v {
            SqlValue::Integer(0) => Ok(false),
            SqlValue::Integer(1) => Ok(true),
            _ => Err(FromSqlError { expected: "0 or 1" }),
        }
    }
}

impl FromSql for f64 {
    fn from_sql(v: &SqlValue) -> Result<Self, FromSqlError> {
        match v {
            SqlValue::Real(f) => Ok(*f),
            #[allow(clippy::cast_precision_loss)]
            SqlValue::Integer(i) => Ok(*i as f64),
            _ => Err(FromSqlError { expected: "real" }),
        }
    }
}

impl FromSql for String {
    fn from_sql(v: &SqlValue) -> Result<Self, FromSqlError> {
        match v {
            SqlValue::Text(s) => Ok(s.clone()),
            _ => Err(FromSqlError { expected: "text" }),
        }
    }
}

impl<T: FromSql> FromSql for Option<T> {
    fn from_sql(v: &SqlValue) -> Result<Self, FromSqlError> {
        match v {
            SqlValue::Null => Ok(None),
            other => T::from_sql(other).map(Some),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqlValue;
    use std::sync::Arc;

    fn row() -> Row {
        let columns: Arc<[String]> = vec![
            "id".to_string(),
            "n".to_string(),
            "flag".to_string(),
            "maybe".to_string(),
            "r".to_string(),
        ]
        .into();
        Row::new(
            columns,
            vec![
                SqlValue::Text("a".into()),
                SqlValue::Integer(42),
                SqlValue::Integer(1),
                SqlValue::Null,
                SqlValue::Real(0.5),
            ],
        )
    }

    #[test]
    fn typed_getters_by_name() {
        let r = row();
        assert_eq!(r.get::<String>("id").unwrap(), "a");
        assert_eq!(r.get::<i64>("n").unwrap(), 42);
        assert_eq!(r.get::<u32>("n").unwrap(), 42);
        assert!(r.get::<bool>("flag").unwrap());
        assert_eq!(r.get::<Option<String>>("maybe").unwrap(), None);
        assert_eq!(r.get::<Option<i64>>("n").unwrap(), Some(42));
        assert_eq!(r.get::<f64>("r").unwrap(), 0.5);
    }

    #[test]
    fn decode_errors_name_the_column() {
        let r = row();
        assert_eq!(
            r.get::<i64>("nope"),
            Err(DecodeError::MissingColumn("nope".into()))
        );
        let e = r.get::<i64>("id").unwrap_err();
        assert!(
            matches!(&e, DecodeError::Type { column, .. } if column == "id"),
            "{e}"
        );
        assert!(r.get::<String>("maybe").is_err(), "NULL is not a String");
        let neg: Row = Row::new(vec!["x".to_string()].into(), vec![SqlValue::Integer(-1)]);
        assert!(neg.get::<u32>("x").is_err());
        let two: Row = Row::new(vec!["b".to_string()].into(), vec![SqlValue::Integer(2)]);
        assert!(two.get::<bool>("b").is_err(), "booleans are exactly 0 or 1");
    }
}
