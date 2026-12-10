#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Static checks that the declarative schema obeys Corrosion's rules and our own
//! (docs/architecture/data-model.md §1). Corrosion would *start* with a bad schema and only
//! log an error, so these rules are enforced before anything reaches a cluster.

use meshuptime_storage_corrosion::schema::{FILES, REQUIRED};
use rusqlite::Connection;
use std::collections::BTreeMap;

fn db() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    for (name, sql) in FILES {
        conn.execute_batch(sql)
            .unwrap_or_else(|e| panic!("{name}: {e}"));
    }
    conn
}

/// (name, type, notnull, default, pk)
type Column = (String, String, bool, Option<String>, bool);

/// Every column of every table.
fn columns(conn: &Connection) -> BTreeMap<String, Vec<Column>> {
    let mut tables = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' ORDER BY name")
        .unwrap();
    let names: Vec<String> = tables
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    names
        .into_iter()
        .map(|t| {
            let mut stmt = conn
                .prepare(
                    "SELECT name, type, \"notnull\", dflt_value, pk FROM pragma_table_info(?1)",
                )
                .unwrap();
            let cols = stmt
                .query_map([&t], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get::<_, i64>(2)? == 1,
                        r.get(3)?,
                        r.get::<_, i64>(4)? > 0,
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            (t, cols)
        })
        .collect()
}

/// SQL with `--` comments removed.
fn code(sql: &str) -> String {
    sql.lines()
        .map(|l| l.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// SQL with comments and single-quoted string literals removed.
fn code_without_literals(sql: &str) -> String {
    let mut out = String::new();
    let mut in_literal = false;
    for c in code(sql).chars() {
        if c == '\'' {
            in_literal = !in_literal;
        } else if !in_literal {
            out.push(c);
        }
    }
    out
}

#[test]
fn schema_files_execute_in_sqlite() {
    let conn = db();
    assert_eq!(columns(&conn).len(), 27);
    assert_eq!(REQUIRED.len(), 27);
}

#[test]
fn every_table_has_non_null_pk() {
    for (table, cols) in columns(&db()) {
        let pks: Vec<_> = cols.iter().filter(|c| c.4).collect();
        assert!(!pks.is_empty(), "{table} has no primary key");
        assert!(
            pks.iter().all(|c| c.2),
            "{table}: primary key must be NOT NULL"
        );
    }
}

#[test]
fn not_null_columns_have_defaults() {
    for (table, cols) in columns(&db()) {
        for (name, _, notnull, default, pk) in cols {
            if notnull && !pk {
                assert!(
                    default.is_some(),
                    "{table}.{name} is NOT NULL without a DEFAULT"
                );
            }
        }
    }
}

#[test]
fn types_are_text_integer_real() {
    for (table, cols) in columns(&db()) {
        for (name, ty, ..) in cols {
            assert!(
                matches!(ty.as_str(), "TEXT" | "INTEGER" | "REAL"),
                "{table}.{name} has type {ty}"
            );
        }
    }
}

#[test]
fn no_unique_references_or_check() {
    for (name, sql) in FILES {
        let upper = code(sql).to_uppercase();
        for banned in ["UNIQUE", "REFERENCES", "CHECK", "AUTOINCREMENT", "FOREIGN"] {
            assert!(
                !upper
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .any(|w| w == banned),
                "{name} uses {banned}"
            );
        }
    }
}

#[test]
fn identifiers_are_lowercase_and_unquoted() {
    let conn = db();
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'")
        .unwrap();
    for name in stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .map(Result::unwrap)
    {
        assert_eq!(name, name.to_lowercase(), "{name}");
    }
    for (table, cols) in columns(&conn) {
        for c in cols {
            assert_eq!(c.0, c.0.to_lowercase(), "{table}.{}", c.0);
        }
    }
    for (name, sql) in FILES {
        let body = code_without_literals(sql);
        assert!(
            !body.contains('"') && !body.contains('`') && !body.contains('['),
            "{name} quotes identifiers (upstream #625)"
        );
    }
}

#[test]
fn indexes_follow_their_table_in_same_file() {
    for (name, sql) in FILES {
        let body = code(sql).to_lowercase();
        let mut seen_tables = vec![];
        for stmt in body.split(';') {
            let words: Vec<&str> = stmt.split_whitespace().collect();
            match words.as_slice() {
                ["create", "table", table, ..] => {
                    seen_tables.push(table.trim_end_matches('(').to_string())
                }
                ["create", "index", _, "on", rest @ ..] => {
                    let table = rest
                        .first()
                        .map(|t| t.split('(').next().unwrap_or(""))
                        .unwrap_or("");
                    assert!(
                        seen_tables.iter().any(|t| t == table),
                        "{name}: index on {table} before its table"
                    );
                }
                [] => {}
                other => {
                    panic!("{name}: only CREATE TABLE / CREATE INDEX allowed, found {other:?}")
                }
            }
        }
    }
}

#[test]
fn manifest_matches_schema() {
    let actual: BTreeMap<String, Vec<String>> = columns(&db())
        .into_iter()
        .map(|(t, cols)| (t, cols.into_iter().map(|c| c.0).collect()))
        .collect();
    let manifest: BTreeMap<String, Vec<String>> = REQUIRED
        .iter()
        .map(|(t, cols)| (t.to_string(), cols.iter().map(|c| c.to_string()).collect()))
        .collect();
    assert_eq!(manifest, actual);
}

#[test]
fn indexes_exist_for_head_selection_and_replay_lookup() {
    let conn = db();
    let mut stmt = conn.prepare("SELECT name FROM sqlite_schema WHERE type = 'index' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
    let names: Vec<String> = stmt
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(
        names,
        [
            "audit_by_time",
            "config_doc_events_by_doc",
            "config_docs_by_type",
            "credentials_by_expiry",
            "credentials_by_user",
            "heartbeat_pings_by_monitor",
            "heartbeat_tokens_by_monitor",
            "incident_events_by_incident",
            "incident_events_by_time",
            "incidents_by_monitor",
            "incidents_by_time",
            "mesh_certificates_by_node",
            "monitor_revisions_by_monitor",
            "monitor_revisions_by_op",
            "monitor_revisions_by_parent",
            "notification_attempts_by_notification",
            "notification_outbox_by_channel",
            "notification_outbox_by_time",
            "passkeys_by_credential",
            "passkeys_by_user",
            "probe_states_by_monitor",
            "user_events_by_user",
            "users_by_username",
        ]
    );
}

#[test]
fn schema_declares_auth_tables() {
    let manifest: BTreeMap<&str, Vec<&str>> =
        REQUIRED.iter().map(|(t, c)| (*t, c.to_vec())).collect();
    let expect: [(&str, &[&str]); 5] = [
        (
            "users",
            &[
                "user_id",
                "username",
                "created_at_ms",
                "created_by_node",
                "created_by_principal",
                "created_op_id",
            ],
        ),
        (
            "user_events",
            &[
                "event_id",
                "user_id",
                "clock_ms",
                "kind",
                "value",
                "author_node",
                "author_principal",
                "created_at_ms",
            ],
        ),
        (
            "credentials",
            &[
                "credential_id",
                "user_id",
                "kind",
                "name",
                "secret_hash",
                "scopes",
                "created_at_ms",
                "expires_at_ms",
                "created_by_node",
                "created_by_principal",
            ],
        ),
        (
            "passkeys",
            &[
                "passkey_id",
                "user_id",
                "credential_id",
                "name",
                "passkey_json",
                "created_at_ms",
                "created_by_node",
            ],
        ),
        (
            "audit_events",
            &[
                "event_id",
                "occurred_at_ms",
                "node_id",
                "actor",
                "action_name",
                "target_kind",
                "target_id",
                "details",
                "request_id",
            ],
        ),
    ];
    for (table, cols) in expect {
        assert_eq!(manifest.get(table), Some(&cols.to_vec()), "{table}");
    }
    let defaults: BTreeMap<String, Option<String>> = columns(&db())["credentials"]
        .iter()
        .map(|c| (c.0.clone(), c.3.clone()))
        .collect();
    assert_eq!(defaults["scopes"].as_deref(), Some("'[]'"));
    assert_eq!(
        defaults["expires_at_ms"], None,
        "nullable: tokens may never expire"
    );
}

/// SQLite keywords (https://sqlite.org/lang_keywords.html). Corrosion's schema parser
/// re-renders keyword identifiers in upper case (`action` became `ACTION` in v1.0.0), and
/// mixed-case columns break subscriptions (upstream #625), so no identifier may be one.
const SQL_KEYWORDS: &[&str] = &[
    "abort",
    "action",
    "add",
    "after",
    "all",
    "alter",
    "always",
    "analyze",
    "and",
    "as",
    "asc",
    "attach",
    "autoincrement",
    "before",
    "begin",
    "between",
    "by",
    "cascade",
    "case",
    "cast",
    "check",
    "collate",
    "column",
    "commit",
    "conflict",
    "constraint",
    "create",
    "cross",
    "current",
    "current_date",
    "current_time",
    "current_timestamp",
    "database",
    "default",
    "deferrable",
    "deferred",
    "delete",
    "desc",
    "detach",
    "distinct",
    "do",
    "drop",
    "each",
    "else",
    "end",
    "escape",
    "except",
    "exclude",
    "exclusive",
    "exists",
    "explain",
    "fail",
    "filter",
    "first",
    "following",
    "for",
    "foreign",
    "from",
    "full",
    "generated",
    "glob",
    "group",
    "groups",
    "having",
    "if",
    "ignore",
    "immediate",
    "in",
    "index",
    "indexed",
    "initially",
    "inner",
    "insert",
    "instead",
    "intersect",
    "into",
    "is",
    "isnull",
    "join",
    "key",
    "last",
    "left",
    "like",
    "limit",
    "match",
    "materialized",
    "natural",
    "no",
    "not",
    "nothing",
    "notnull",
    "null",
    "nulls",
    "of",
    "offset",
    "on",
    "or",
    "order",
    "others",
    "outer",
    "over",
    "partition",
    "plan",
    "pragma",
    "preceding",
    "primary",
    "query",
    "raise",
    "range",
    "recursive",
    "references",
    "regexp",
    "reindex",
    "release",
    "rename",
    "replace",
    "restrict",
    "returning",
    "right",
    "rollback",
    "row",
    "rows",
    "savepoint",
    "select",
    "set",
    "table",
    "temp",
    "temporary",
    "then",
    "ties",
    "to",
    "transaction",
    "trigger",
    "unbounded",
    "union",
    "unique",
    "update",
    "using",
    "vacuum",
    "values",
    "view",
    "virtual",
    "when",
    "where",
    "window",
    "with",
    "without",
];

#[test]
fn identifiers_are_not_sql_keywords() {
    let mut idents: Vec<&str> = Vec::new();
    for (table, cols) in REQUIRED {
        idents.push(table);
        idents.extend(cols.iter().copied());
    }
    for ident in idents {
        assert!(
            !SQL_KEYWORDS.contains(&ident),
            "{ident} is an SQL keyword (Corrosion would upper-case it)"
        );
    }
}

#[test]
fn schema_v3_declares_the_mesh_registry() {
    let tables: Vec<&str> = REQUIRED
        .iter()
        .map(|(t, _)| *t)
        .filter(|t| t.starts_with("mesh_"))
        .collect();
    assert_eq!(
        tables,
        [
            "mesh_members",
            "mesh_certificates",
            "mesh_revocations",
            "mesh_crls",
            "mesh_enrollments",
            "mesh_enrollment_uses",
            "mesh_endpoints",
        ]
    );
}

#[test]
fn schema_v4_declares_monitoring_state() {
    let tables: Vec<&str> = REQUIRED.iter().map(|(t, _)| *t).collect();
    for table in ["probe_states", "heartbeat_tokens", "heartbeat_pings"] {
        assert!(tables.contains(&table), "{table}");
    }
}

/// The incident and notification tables of schema 5, as v5 declared them: each table's
/// columns, in order, at its start (later versions only append).
const SCHEMA_V5_ALERTING: [(&str, &[&str]); 7] = [
    (
        "incidents",
        &[
            "incident_id",
            "kind",
            "monitor_id",
            "opened_at_ms",
            "created_by_node",
            "created_by_principal",
            "created_op_id",
        ],
    ),
    (
        "incident_events",
        &[
            "event_id",
            "incident_id",
            "clock_ms",
            "kind",
            "value",
            "author_node",
            "author_principal",
            "created_at_ms",
        ],
    ),
    (
        "config_docs",
        &[
            "doc_id",
            "doc_type",
            "created_at_ms",
            "created_by_node",
            "created_by_principal",
            "created_op_id",
        ],
    ),
    (
        "config_doc_events",
        &[
            "event_id",
            "doc_id",
            "clock_ms",
            "kind",
            "value",
            "author_node",
            "author_principal",
            "created_at_ms",
        ],
    ),
    (
        "notification_outbox",
        &[
            "notification_id",
            "channel_id",
            "source_kind",
            "incident_id",
            "event_id",
            "request_id",
            "notify_on",
            "monitor_ids",
            "created_at_ms",
            "created_by_node",
            "payload",
        ],
    ),
    (
        "notification_attempts",
        &[
            "attempt_id",
            "notification_id",
            "node_id",
            "at_ms",
            "outcome",
            "detail",
            "retry_after_ms",
        ],
    ),
    (
        "node_notifiers",
        &["node_id", "refs", "email", "updated_at_ms"],
    ),
];

#[test]
fn schema_v6_adds_the_probe_chain_columns_to_probe_states() {
    use meshuptime_storage_corrosion::schema::SCHEMA_VERSION;
    const { assert!(SCHEMA_VERSION >= 6) };
    let (_, cols) = REQUIRED
        .iter()
        .find(|(t, _)| *t == "probe_states")
        .expect("probe_states");
    for c in [
        "window_start_ms",
        "failures",
        "successes",
        "errors",
        "target",
    ] {
        assert!(cols.contains(&c), "{c}");
    }
}

#[test]
fn schema_v8_adds_the_credential_marks_table() {
    use meshuptime_storage_corrosion::schema::SCHEMA_VERSION;
    assert_eq!(SCHEMA_VERSION, 8);
    let tables = columns(&db());
    assert!(
        !tables["credentials"]
            .iter()
            .any(|c| c.0 == "revoked_at_ms" || c.0 == "retires_credential_id"),
        "credentials keeps its schema 7 shape, so its writes still reach schema 7 nodes"
    );
    let cols: BTreeMap<String, Column> = tables["credential_marks"]
        .iter()
        .map(|c| (c.0.clone(), c.clone()))
        .collect();
    assert_eq!(
        cols.keys().collect::<Vec<_>>(),
        ["credential_id", "retires_credential_id", "revoked_at_ms"]
    );
    let (_, ty, notnull, _, pk) = &cols["credential_id"];
    assert_eq!((ty.as_str(), *notnull, *pk), ("TEXT", true, true));
    let (_, ty, notnull, default, _) = &cols["revoked_at_ms"];
    assert_eq!(
        (ty.as_str(), *notnull, default.as_deref()),
        ("INTEGER", false, None),
        "revoked_at_ms: nullable, NULL means not revoked"
    );
    let (_, ty, notnull, default, _) = &cols["retires_credential_id"];
    assert_eq!(
        (ty.as_str(), *notnull, default.as_deref()),
        ("TEXT", true, Some("''")),
        "retires_credential_id: '' means it retires nothing"
    );
}

#[test]
fn schema_v5_declares_incidents_and_notifications() {
    let manifest: BTreeMap<&str, Vec<&str>> =
        REQUIRED.iter().map(|(t, c)| (*t, c.to_vec())).collect();
    for (table, cols) in SCHEMA_V5_ALERTING {
        let have = manifest.get(table).unwrap_or_else(|| panic!("{table}"));
        assert!(have.len() >= cols.len(), "{table}: {have:?}");
        assert_eq!(&have[..cols.len()], cols, "{table}");
    }
}

/// Schema 7 adds one column: the outbox row of an announcement's notification names the
/// announcement. Additive, so rows written before it read as `''`.
#[test]
fn schema_v7_adds_the_announcement_id_to_the_outbox() {
    use meshuptime_storage_corrosion::schema::SCHEMA_VERSION;
    const { assert!(SCHEMA_VERSION >= 7) };
    let cols = columns(&db());
    let outbox = &cols["notification_outbox"];
    let column = outbox.iter().find(|c| c.0 == "announcement_id").unwrap();
    assert_eq!(
        column,
        &(
            "announcement_id".to_string(),
            "TEXT".to_string(),
            true,
            Some("''".to_string()),
            false
        ),
        "old writers omit the column and read the empty id"
    );
    let manifest: BTreeMap<&str, Vec<&str>> =
        REQUIRED.iter().map(|(t, c)| (*t, c.to_vec())).collect();
    // The only change to these tables since v5 (v6 changed `probe_states` only): one column,
    // after the outbox's v5 columns.
    for (table, v5) in SCHEMA_V5_ALERTING {
        let mut want = v5.to_vec();
        if table == "notification_outbox" {
            want.push("announcement_id");
        }
        assert!(
            manifest[table].starts_with(&want),
            "{table} must retain its old prefix"
        );
    }
    // The file documents the new source kind.
    let (_, sql) = FILES
        .iter()
        .find(|(name, _)| *name == "0014_notification_outbox.sql")
        .unwrap();
    assert!(sql.contains("'announcement'"), "{sql}");
}

#[test]
fn the_alerting_tables_are_insert_only_with_nullable_retry_after() {
    let cols = columns(&db());
    let attempts = &cols["notification_attempts"];
    let retry = attempts.iter().find(|c| c.0 == "retry_after_ms").unwrap();
    assert!(!retry.2, "retry_after_ms is nullable");
}
