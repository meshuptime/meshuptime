#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every SQL statement is static, guard-safe, and valid against the schema.

use corrosion_client::{StatementKind, classify};
use meshuptime_storage_corrosion::schema::{FILES, REQUIRED};
use meshuptime_storage_corrosion::sql::{self, ALL};
use rusqlite::Connection;

fn db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    for (_, s) in FILES {
        conn.execute_batch(s).unwrap();
    }
    conn
}

#[test]
fn every_sql_constant_passes_the_client_guard() {
    for (name, s) in ALL {
        let kind = classify(s).unwrap_or_else(|e| panic!("{name}: {e}"));
        let write = name.starts_with("INSERT_")
            || name.starts_with("UPSERT_")
            || name.starts_with("UPDATE_")
            || name.starts_with("REVOKE_")
            || name.starts_with("DELETE_");
        assert_eq!(
            kind,
            if write {
                StatementKind::Write
            } else {
                StatementKind::Read
            },
            "{name}"
        );
    }
}

#[test]
fn no_select_star_no_or_replace_no_returning() {
    for (name, s) in ALL {
        let u = s.to_uppercase();
        let tight: String = u.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            !tight.contains("SELECT *"),
            "{name}: SELECT * hides schema drift"
        );
        assert!(
            !tight.contains("OR REPLACE") && !tight.starts_with("REPLACE"),
            "{name}: REPLACE resurrects keys (#596)"
        );
        assert!(!tight.contains("RETURNING"), "{name}");
        assert!(
            !tight.contains(" + 1") && !tight.contains("+1"),
            "{name}: no relative updates"
        );
    }
}

#[test]
fn schema_identifiers_are_lowercase_in_sql() {
    let idents: Vec<String> = REQUIRED
        .iter()
        .flat_map(|(t, cols)| {
            std::iter::once(t.to_string()).chain(cols.iter().map(|c| c.to_string()))
        })
        .collect();
    for (name, s) in ALL {
        for word in s.split(|c: char| !c.is_alphanumeric() && c != '_') {
            if idents.iter().any(|i| i.eq_ignore_ascii_case(word)) {
                assert_eq!(
                    word,
                    word.to_lowercase(),
                    "{name}: identifier {word} must be lowercase"
                );
            }
        }
    }
}

#[test]
fn sql_executes_against_schema_in_sqlite() {
    let conn = db();
    for (name, s) in ALL {
        conn.prepare(s).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

#[test]
fn heartbeat_guard_holds_in_sqlite() {
    let conn = db();
    let put = |boot: &str, seq: i64| {
        conn.execute(
            sql::UPSERT_HEARTBEAT,
            rusqlite::params!["n1", boot, seq, 0, "running", 1],
        )
        .unwrap();
    };
    let current = || {
        conn.query_row(
            "SELECT boot_id, seq FROM node_heartbeats WHERE node_id = 'n1'",
            [],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )
        .unwrap()
    };
    put("a", 5);
    put("a", 4);
    assert_eq!(current(), ("a".to_string(), 5));
    put("a", 6);
    assert_eq!(current(), ("a".to_string(), 6));
    put("b", 1);
    assert_eq!(
        current(),
        ("a".to_string(), 6),
        "a new boot below the stored seq is not applied"
    );
    put("b", 7);
    assert_eq!(current(), ("b".to_string(), 7));
}

#[test]
fn keyset_and_json_each_queries_behave_in_sqlite() {
    let conn = db();
    for id in ["b", "a", "c"] {
        conn.execute(sql::INSERT_MONITOR, rusqlite::params![id, 0, "", ""])
            .unwrap();
    }
    let ids = |after: &str| -> Vec<String> {
        let mut st = conn.prepare(sql::LIST_MONITORS).unwrap();
        st.query_map(rusqlite::params![after, 2], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    assert_eq!(ids(""), ["a", "b"]);
    assert_eq!(ids("b"), ["c"]);
    conn.execute(sql::INSERT_MONITOR, rusqlite::params!["a", 99, "x", "y"])
        .unwrap();
    let created: i64 = conn
        .query_row(
            "SELECT created_at_ms FROM monitors WHERE monitor_id = 'a'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        created, 0,
        "ON CONFLICT DO NOTHING keeps the first identity"
    );
    let n = conn
        .execute(sql::DELETE_REVISIONS, rusqlite::params!["[\"x\",\"y\"]"])
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn credential_guards_hold_in_sqlite() {
    let conn = db();
    // A forged bootstrap row that carries an expiry, beside an expired session.
    for (id, kind) in [("b", "bootstrap"), ("s", "session")] {
        conn.execute(
            "INSERT INTO credentials (credential_id, kind, expires_at_ms) VALUES (?1, ?2, 1)",
            rusqlite::params![id, kind],
        )
        .unwrap();
    }
    let expired: Vec<String> = conn
        .prepare(sql::EXPIRED_CREDENTIALS)
        .unwrap()
        .query_map(rusqlite::params![i64::MAX, 10], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(expired, ["s"], "compaction never selects a bootstrap row");

    let kinds: Vec<(String, String)> = conn
        .prepare(sql::CREDENTIAL_KINDS)
        .unwrap()
        .query_map(rusqlite::params![r#"["b","s","x"]"#], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        kinds,
        [
            ("b".to_string(), "bootstrap".to_string()),
            ("s".to_string(), "session".to_string())
        ]
    );

    // Reads join the marks: (revoked_at_ms, retires_credential_id).
    let marks = |id: &str| -> (Option<i64>, String) {
        conn.query_row(sql::GET_CREDENTIAL, rusqlite::params![id], |r| {
            Ok((r.get("revoked_at_ms")?, r.get("retires_credential_id")?))
        })
        .unwrap()
    };
    assert_eq!(marks("b"), (None, String::new()), "no mark row: live");

    let revoke = |at: i64| {
        conn.execute(sql::REVOKE_CREDENTIAL, rusqlite::params!["b", at])
            .unwrap()
    };
    assert_eq!(revoke(5), 1);
    assert_eq!(revoke(6), 0, "a second revoke changes nothing");
    assert_eq!(marks("b"), (Some(5), String::new()), "the first is kept");

    let delete = |id: &str| {
        conn.execute(sql::DELETE_CREDENTIAL, rusqlite::params![id])
            .unwrap()
    };
    assert_eq!(delete("b"), 0, "a bootstrap row is never deleted");
    assert_eq!(delete("s"), 1);

    // An enrollment's mark goes with it; a revocation mark never does.
    conn.execute(
        "INSERT INTO credentials (credential_id, kind) VALUES ('e', 'enrollment')",
        [],
    )
    .unwrap();
    let mark_retires = || {
        conn.execute(sql::INSERT_CREDENTIAL_MARK, rusqlite::params!["e", "b"])
            .unwrap()
    };
    assert_eq!(mark_retires(), 1);
    assert_eq!(mark_retires(), 0, "insert-if-absent");
    assert_eq!(marks("e"), (None, "b".to_string()));
    let delete_mark = |id: &str| {
        conn.execute(sql::DELETE_CREDENTIAL_MARK, rusqlite::params![id])
            .unwrap()
    };
    assert_eq!(delete_mark("b"), 0, "a revocation mark is never deleted");
    assert_eq!(delete_mark("e"), 1);
    assert_eq!(marks("b"), (Some(5), String::new()));
}

#[test]
fn any_passkey_counts_at_most_one_row_in_sqlite() {
    let conn = db();
    let any = || -> i64 {
        conn.query_row(sql::ANY_PASSKEY, [], |r| r.get("n"))
            .unwrap()
    };
    assert_eq!(any(), 0);
    for id in ["p1", "p2"] {
        conn.execute(
            "INSERT INTO passkeys (passkey_id) VALUES (?1)",
            rusqlite::params![id],
        )
        .unwrap();
    }
    assert_eq!(any(), 1, "stops at the first row");
}
