#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The schema files are accepted by the real Corrosion v1.0.0 (which only *logs* schema errors).

use meshuptime_storage_corrosion::schema::REQUIRED;
use meshuptime_testkit::{CorrosionBinary, CorrosionNode, NodeOptions};

#[tokio::test]
async fn schema_applies_in_real_corrosion() {
    let node = CorrosionNode::start(&CorrosionBinary::locate().unwrap(), NodeOptions::default())
        .await
        .unwrap();
    assert!(
        !node.logs().contains("could not execute schema"),
        "{}",
        node.logs()
    );
    for (table, cols) in REQUIRED {
        let resp = reqwest::Client::new()
            .post(node.api_url().join("v1/queries").unwrap())
            .bearer_auth(node.token())
            .json(&serde_json::json!({"query": "SELECT name FROM pragma_table_info(?)", "params": [table]}))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let body = resp.text().await.unwrap();
        let mut got: Vec<String> = body
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter_map(|ev| {
                ev.get("row")
                    .and_then(|r| r[1][0].as_str().map(str::to_string))
            })
            .collect();
        got.sort();
        let mut want: Vec<String> = cols.iter().map(|c| c.to_string()).collect();
        want.sort();
        assert_eq!(got, want, "{table}");
    }
}

/// Schema 8: the real binary creates `credential_marks` with the shape the lint expects
/// (`revoked_at_ms` nullable, `retires_credential_id` defaulting to `''`), and the joined
/// credential read gives an unmarked row "not revoked" and "retires nothing". On this one
/// node, a later revoke keeps the first timestamp.
#[tokio::test]
async fn schema_8_credential_marks_in_real_corrosion() {
    use corrosion_client::{ClientConfig, CorrosionClient, Idempotency, Statement};
    use meshuptime_storage_corrosion::sql;
    let node = CorrosionNode::start(&CorrosionBinary::locate().unwrap(), NodeOptions::default())
        .await
        .unwrap();
    let mut cfg = ClientConfig::new(node.api_url());
    cfg.bearer_token = Some(node.token().to_string().into());
    let c = CorrosionClient::new(cfg).unwrap();

    let cols = c
        .query(&Statement::new(
            "SELECT name, \"notnull\" AS required, dflt_value, pk FROM pragma_table_info('credential_marks') \
             ORDER BY name",
        ))
        .await
        .unwrap()
        .rows;
    let shape: Vec<(String, i64, Option<String>, i64)> = cols
        .iter()
        .map(|r| {
            (
                r.get("name").unwrap(),
                r.get("required").unwrap(),
                r.get("dflt_value").unwrap(),
                r.get("pk").unwrap(),
            )
        })
        .collect();
    assert_eq!(
        shape,
        [
            ("credential_id".to_string(), 1, None, 1),
            (
                "retires_credential_id".to_string(),
                1,
                Some("''".to_string()),
                0
            ),
            ("revoked_at_ms".to_string(), 0, None, 0),
        ]
    );

    c.transaction(
        &[Statement::new(
            "INSERT INTO credentials (credential_id, kind) VALUES ('c1', 'bootstrap')",
        )],
        Idempotency::Idempotent,
    )
    .await
    .unwrap();
    let marks = || async {
        c.query(&Statement::new(sql::GET_CREDENTIAL).bind("c1"))
            .await
            .unwrap()
            .rows
            .iter()
            .map(|r| {
                (
                    r.get::<Option<i64>>("revoked_at_ms").unwrap(),
                    r.get::<String>("retires_credential_id").unwrap(),
                )
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(marks().await, [(None, String::new())]);
    for at in [5_i64, 6] {
        c.transaction(
            &[Statement::new(sql::REVOKE_CREDENTIAL).bind("c1").bind(at)],
            Idempotency::Idempotent,
        )
        .await
        .unwrap();
    }
    assert_eq!(marks().await, [(Some(5), String::new())]);
}
