//! Client-side statement guard. Corrosion v1.0.0 executes whatever SQL it is sent; some
//! statements silently break replication (`COMMIT` inside a transaction, upstream #624/#543),
//! DDL commits locally but never replicates, `RETURNING` fails, and `REPLACE` is
//! delete-then-insert (primary-key resurrection, #596). This guard rejects them before any
//! network I/O. It is defence in depth: application SQL is static and reviewed.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatementKind {
    /// For `/v1/queries` (and subscriptions).
    Read,
    /// For `/v1/transactions`.
    Write,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GuardError {
    #[error("empty statement")]
    Empty,
    #[error("more than one statement")]
    MultipleStatements,
    #[error("statements starting with {0} are not allowed")]
    Forbidden(String),
    #[error(
        "REPLACE / INSERT OR REPLACE is not allowed (delete-then-insert resurrects primary keys)"
    )]
    Replace,
    #[error("only INSERT OR IGNORE is allowed among INSERT OR conflict clauses")]
    ConflictClause,
    #[error("RETURNING is not supported by Corrosion transactions")]
    Returning,
    #[error("unterminated literal or comment")]
    Unterminated,
    #[error("read statements belong in queries, not transactions")]
    ReadInTransaction,
    #[error("write statements belong in transactions, not queries")]
    WriteInQuery,
}

/// Upper-cased words outside literals and comments, plus whether anything follows a `;`.
fn scan(sql: &str) -> Result<(Vec<String>, bool), GuardError> {
    let chars: Vec<char> = sql.chars().collect();
    let mut words = Vec::new();
    let mut i = 0;
    let mut after_semicolon = false;
    let mut trailing_content = false;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if c == '-' && next == Some('-') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && next == Some('*') {
            i += 2;
            loop {
                if i + 1 >= chars.len() {
                    return Err(GuardError::Unterminated);
                }
                if chars[i] == '*' && chars[i + 1] == '/' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if after_semicolon {
            trailing_content = true;
        }
        if c == '\'' || c == '"' || c == '`' || c == '[' {
            let close = if c == '[' { ']' } else { c };
            i += 1;
            loop {
                if i >= chars.len() {
                    return Err(GuardError::Unterminated);
                }
                if chars[i] == close {
                    // Doubled quote is an escaped quote inside the literal.
                    if close != ']' && chars.get(i + 1) == Some(&close) {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if c == ';' {
            after_semicolon = true;
            i += 1;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            words.push(chars[start..i].iter().collect::<String>().to_uppercase());
            continue;
        }
        i += 1;
    }
    Ok((words, trailing_content))
}

/// Classify a statement as read or write, rejecting anything unsafe for Corrosion.
pub fn classify(sql: &str) -> Result<StatementKind, GuardError> {
    let (words, trailing_content) = scan(sql)?;
    if trailing_content {
        return Err(GuardError::MultipleStatements);
    }
    let first = words.first().ok_or(GuardError::Empty)?;
    let is_write_word = |w: &String| matches!(w.as_str(), "INSERT" | "UPDATE" | "DELETE");
    let kind = match first.as_str() {
        "SELECT" => StatementKind::Read,
        "WITH" if words.iter().any(is_write_word) => StatementKind::Write,
        "WITH" => StatementKind::Read,
        "INSERT" | "UPDATE" | "DELETE" => StatementKind::Write,
        "REPLACE" => return Err(GuardError::Replace),
        other => return Err(GuardError::Forbidden(other.to_string())),
    };
    if kind == StatementKind::Write {
        if words.iter().any(|w| w == "REPLACE") {
            return Err(GuardError::Replace);
        }
        if words.iter().any(|w| w == "RETURNING") {
            return Err(GuardError::Returning);
        }
        // `INSERT OR IGNORE` is the one allowed conflict clause.
        for (i, w) in words.iter().enumerate() {
            if w == "INSERT"
                && words.get(i + 1).is_some_and(|n| n == "OR")
                && words.get(i + 2).is_none_or(|n| n != "IGNORE")
            {
                return Err(GuardError::ConflictClause);
            }
        }
    }
    Ok(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_accepts_reads() {
        for s in [
            "SELECT 1",
            "  -- c\nSELECT ';' FROM t",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "/* lead */ select name from pragma_table_info(?)",
            "SELECT 1;",
            "SELECT 'a;b' /* ; */ FROM t -- ;",
        ] {
            assert_eq!(classify(s), Ok(StatementKind::Read), "{s}");
        }
    }

    #[test]
    fn guard_accepts_writes() {
        for s in [
            "INSERT INTO t (a) VALUES (?) ON CONFLICT(a) DO NOTHING",
            "INSERT OR IGNORE INTO t (a) VALUES (?)",
            "UPDATE t SET a=? WHERE b=?",
            "DELETE FROM t WHERE a=?",
            "WITH x AS (SELECT 1) INSERT INTO t SELECT * FROM x",
            "INSERT INTO t (a) VALUES ('returning; drop')",
        ] {
            assert_eq!(classify(s), Ok(StatementKind::Write), "{s}");
        }
    }

    #[test]
    fn guard_rejects_dangerous() {
        for s in [
            "BEGIN",
            "COMMIT",
            "END",
            "ROLLBACK",
            "SAVEPOINT x",
            "RELEASE x",
            "INSERT OR REPLACE INTO t VALUES (1)",
            "INSERT OR ROLLBACK INTO t VALUES (1)",
            "REPLACE INTO t VALUES (1)",
            "CREATE TABLE x (a)",
            "DROP TABLE t",
            "ALTER TABLE t ADD COLUMN b",
            "PRAGMA writable_schema=1",
            "ATTACH 'x' AS y",
            "VACUUM",
            "SELECT 1; SELECT 2",
            "SELECT 1; -- c\n DELETE FROM t",
            "INSERT INTO t (a) VALUES (1) RETURNING a",
            "",
            "   -- only a comment",
            "SELECT 'unterminated",
        ] {
            assert!(classify(s).is_err(), "{s:?} must be rejected");
        }
    }

    #[test]
    fn rejection_reasons_are_specific() {
        assert_eq!(
            classify("COMMIT"),
            Err(GuardError::Forbidden("COMMIT".into()))
        );
        assert_eq!(
            classify("SELECT 1; SELECT 2"),
            Err(GuardError::MultipleStatements)
        );
        assert_eq!(
            classify("INSERT INTO t VALUES (1) RETURNING *"),
            Err(GuardError::Returning)
        );
        assert_eq!(
            classify("REPLACE INTO t VALUES (1)"),
            Err(GuardError::Replace)
        );
    }
}
