//! One SQL statement with positional parameters.

use crate::guard::{GuardError, StatementKind, classify};
use crate::value::SqlValue;
use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use std::borrow::Cow;

/// Sent as Corrosion's verbose form `{"query": ..., "params": [...]}`.
#[derive(Clone, Debug, PartialEq)]
pub struct Statement {
    sql: Cow<'static, str>,
    params: Vec<SqlValue>,
}

impl Statement {
    pub fn new(sql: impl Into<Cow<'static, str>>) -> Self {
        Statement {
            sql: sql.into(),
            params: Vec::new(),
        }
    }

    /// Bind the next positional (`?`) parameter.
    #[must_use]
    pub fn bind(mut self, value: impl Into<SqlValue>) -> Self {
        self.params.push(value.into());
        self
    }

    pub fn sql(&self) -> &str {
        &self.sql
    }

    pub fn params(&self) -> &[SqlValue] {
        &self.params
    }

    /// Run the safety guard (see [`classify`]).
    pub fn kind(&self) -> Result<StatementKind, GuardError> {
        classify(&self.sql)
    }
}

impl Serialize for Statement {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        let mut map = s.serialize_map(Some(2))?;
        map.serialize_entry("query", self.sql.as_ref())?;
        map.serialize_entry("params", &self.params)?;
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqlValue;

    #[test]
    fn statement_wire_form() {
        let s = Statement::new("SELECT ? , ?").bind("x").bind(2_i64);
        assert_eq!(
            serde_json::to_value(&s).unwrap(),
            serde_json::json!({"query":"SELECT ? , ?","params":["x",2]})
        );
        assert_eq!(
            s.params(),
            &[SqlValue::Text("x".into()), SqlValue::Integer(2)]
        );
        assert_eq!(s.sql(), "SELECT ? , ?");
    }

    #[test]
    fn statement_without_params_sends_empty_list() {
        assert_eq!(
            serde_json::to_value(Statement::new("SELECT 1")).unwrap(),
            serde_json::json!({"query":"SELECT 1","params":[]})
        );
    }
}
