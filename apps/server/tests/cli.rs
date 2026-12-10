#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `meshuptime` binary's command-line behaviour.

use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_meshuptime"))
}

#[test]
fn openapi_output_is_byte_identical_across_runs() {
    let a = bin().arg("openapi").output().unwrap();
    let b = bin().arg("openapi").output().unwrap();
    assert!(a.status.success(), "{}", String::from_utf8_lossy(&a.stderr));
    assert_eq!(a.stdout, b.stdout);
    let text = String::from_utf8(a.stdout).unwrap();
    assert!(
        text.starts_with('{') && text.ends_with("}\n"),
        "pretty JSON plus trailing newline"
    );
    assert!(
        text.contains("\"openapi\": \"3.1.0\""),
        "{}",
        &text[..200.min(text.len())]
    );
}

#[test]
fn openapi_writes_the_same_bytes_to_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("openapi.json");
    let status = bin()
        .args(["openapi", "--output"])
        .arg(&path)
        .status()
        .unwrap();
    assert!(status.success());
    let stdout = bin().arg("openapi").output().unwrap().stdout;
    assert_eq!(std::fs::read(&path).unwrap(), stdout);
}

#[test]
fn healthcheck_exit_codes() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let addr = rt.block_on(async {
        let app = axum::Router::new()
            .route("/ok", axum::routing::get(|| async { "ok" }))
            .route(
                "/down",
                axum::routing::get(|| async {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, "down")
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        addr
    });
    let run = |path: &str| {
        bin()
            .args(["healthcheck", "--url", &format!("http://{addr}{path}")])
            .status()
            .unwrap()
    };
    assert!(run("/ok").success());
    assert!(!run("/down").success());
    let refused = bin()
        .args([
            "healthcheck",
            "--url",
            "http://127.0.0.1:9/livez",
            "--timeout-ms",
            "500",
        ])
        .status()
        .unwrap();
    assert!(!refused.success());
}

#[test]
fn users_commands_fail_cleanly_without_corrosion() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &["users", "create-admin", "--username", "admin"][..],
        &["users", "enroll", "--username", "admin"][..],
        &[
            "tokens",
            "create",
            "--name",
            "tf",
            "--scope",
            "monitors:write",
        ][..],
        &["tokens", "list"][..],
        // Every kind the API lists, bootstrap included, gets past argument parsing.
        &["tokens", "list", "--kind", "personal"][..],
        &["tokens", "list", "--kind", "cluster"][..],
        &["tokens", "list", "--kind", "bootstrap"][..],
        &["tokens", "revoke", "00000000-0000-0000-0000-000000000001"][..],
    ] {
        let out = bin()
            .args(args)
            .env_clear()
            .env("MESHUPTIME__NODE__DATA_DIR", dir.path())
            .env("MESHUPTIME__CORROSION__API_URL", "http://127.0.0.1:9/")
            .env("MESHUPTIME__CORROSION__CONNECT_TIMEOUT_MS", "200")
            .env("MESHUPTIME__CORROSION__MAX_ATTEMPTS", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.starts_with("error: "), "{args:?}: {stderr}");
        assert!(out.stdout.is_empty(), "nothing on stdout when it fails");
    }
    let help = bin().args(["users", "--help"]).output().unwrap();
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(
        text.contains("create-admin") && text.contains("enroll"),
        "{text}"
    );
}

#[test]
fn authority_create_writes_a_private_bundle() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("b.json");
    let run = bin()
        .args(["authority", "create", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        std::fs::metadata(&out).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let bundle = meshuptime_orchestrator::authority::AuthorityBundle::read(&out).unwrap();
    let stdout = String::from_utf8(run.stdout).unwrap();
    assert!(stdout.contains(&bundle.cluster_id.to_string()), "{stdout}");
    assert!(
        !stdout.contains("PRIVATE KEY"),
        "the key must not be printed"
    );
}

#[test]
fn authority_create_refuses_to_overwrite_an_existing_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("b.json");
    let create = || {
        bin()
            .args(["authority", "create", "--out"])
            .arg(&out)
            .output()
            .unwrap()
    };
    assert!(create().status.success());
    let first = std::fs::read(&out).unwrap();
    let second = create();
    assert!(!second.status.success());
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(stderr.contains(out.to_str().unwrap()), "{stderr}");
    assert!(stderr.contains("nothing was written"), "{stderr}");
    assert_eq!(std::fs::read(&out).unwrap(), first);
}

#[test]
fn serve_refuses_init_or_join_together_with_auto_join() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("meshuptime.toml");
    std::fs::write(
        &config,
        format!(
            "[node]\ndata_dir = \"{data}\"\n\n[orchestration]\nadvertise_host = \"127.0.0.1\"\nauthority_bundle_file = \"{bundle}\"\n\n[orchestration.auto_join]\nmay_init = true\n",
            data = dir.path().join("data").display(),
            bundle = dir.path().join("authority.json").display(),
        ),
    )
    .unwrap();
    for flags in [&["--init"][..], &["--join", "/nonexistent/package"][..]] {
        let out = bin()
            .args(["serve", "--config"])
            .arg(&config)
            .args(flags)
            .env_clear()
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{flags:?}: {stderr}");
        assert!(
            stderr.contains("cannot be combined with orchestration.auto_join"),
            "{flags:?}: {stderr}"
        );
        assert!(
            !dir.path().join("data/mesh/state.json").exists(),
            "nothing was initialized"
        );
    }
}

#[test]
fn tokens_rejects_an_unknown_scope_and_documents_its_subcommands() {
    let dir = tempfile::tempdir().unwrap();
    let out = bin()
        .args([
            "tokens",
            "create",
            "--name",
            "tf",
            "--scope",
            "monitors:everything",
        ])
        .env_clear()
        .env("MESHUPTIME__NODE__DATA_DIR", dir.path())
        .env("MESHUPTIME__CORROSION__API_URL", "http://127.0.0.1:9/")
        .env("MESHUPTIME__CORROSION__CONNECT_TIMEOUT_MS", "200")
        .env("MESHUPTIME__CORROSION__MAX_ATTEMPTS", "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_ne!(out.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("monitors:everything"), "{stderr}");
    assert!(out.stdout.is_empty());
    let help = bin().args(["tokens", "--help"]).output().unwrap();
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(
        text.contains("create") && text.contains("list") && text.contains("revoke"),
        "{text}"
    );
    // `list` and `revoke` cover bootstrap tokens too.
    let help = bin().args(["tokens", "list", "--help"]).output().unwrap();
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(
        text.contains("[possible values: personal, cluster, bootstrap]"),
        "{text}"
    );
    let help = bin().args(["tokens", "revoke", "--help"]).output().unwrap();
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("bootstrap"), "{text}");
    let refused = bin()
        .args(["tokens", "list", "--kind", "session"])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("bootstrap"), "{stderr}");
}
