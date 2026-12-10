#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Phase 0 against real Corrosion processes on real sockets.
//!
//! Needs the post-quantum build (`cargo xtask corrosion build-patched`) and the stock v1.0.0
//! binary (`cargo xtask corrosion fetch`), which shows what upstream accepts. Run with
//! `cargo test -p meshuptime-pqtls --features integration --test corrosion_pq -- --nocapture`
//! to see the gate reports and negotiated parameters.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use meshuptime_pqtls::certinfo::inspect;
use meshuptime_pqtls::gate::Gate;
use meshuptime_pqtls::pki::{CertificateAuthority, Identity, KeyKind, Validity};
use meshuptime_pqtls::policy::TransportPolicy;
use meshuptime_pqtls::probe::{
    CLASSICAL_KX_GROUPS, CLASSICAL_SIGNATURE_SCHEMES, Offer, Verdict, probe,
};
use meshuptime_pqtls::wire::WireTap;
use meshuptime_testkit::{
    CorrosionBinary, CorrosionNode, NodeOptions, NodeTls, TestkitError, TlsPolicySettings,
    eventually, repo_root,
};
use rustls::{NamedGroup, ProtocolVersion, SignatureScheme};

const LOOPBACK: &str = "127.0.0.1";
const REPLICATION: Duration = Duration::from_secs(60);

/// A node's certificate files (issued by `ca` for 127.0.0.1) and its TLS settings.
struct NodeFiles {
    _dir: tempfile::TempDir,
    tls: NodeTls,
    client: Identity,
}

fn node_files(
    ca: &CertificateAuthority,
    name: &str,
    kind: KeyKind,
    settings: TlsPolicySettings,
) -> NodeFiles {
    let dir = tempfile::tempdir().unwrap();
    let path = |file: &str| dir.path().join(file);
    ca.write_certificate(&path("ca.pem")).unwrap();
    ca.issue_server(name, &[LOOPBACK.parse().unwrap()], kind, Validity::days(1))
        .unwrap()
        .write_files(&path("server.pem"), &path("server.key"))
        .unwrap();
    let client = ca.issue_client(name, kind, Validity::days(1)).unwrap();
    client
        .write_files(&path("client.pem"), &path("client.key"))
        .unwrap();
    let tls = NodeTls {
        cert_file: path("server.pem"),
        key_file: path("server.key"),
        ca_file: path("ca.pem"),
        client: Some((path("client.pem"), path("client.key"))),
        policy: settings,
    };
    NodeFiles {
        _dir: dir,
        tls,
        client,
    }
}

fn policy_settings(policy: &TransportPolicy) -> TlsPolicySettings {
    TlsPolicySettings {
        kx_groups: Some(policy.corrosion_kx_groups()),
        signature_schemes: Some(policy.corrosion_signature_schemes()),
        session_resumption: Some(false),
        crl_file: None,
    }
}

fn mesh_ca() -> CertificateAuthority {
    CertificateAuthority::generate("phase 0 mesh", KeyKind::MlDsa65, Validity::days(1)).unwrap()
}

fn options(tls: &NodeTls, bootstrap: Vec<SocketAddr>) -> NodeOptions {
    NodeOptions {
        schema_dirs: vec![repo_root().join("crates/testkit/fixtures/kv-schema")],
        bootstrap,
        tls: Some(tls.clone()),
        ..NodeOptions::default()
    }
}

async fn post(node: &CorrosionNode, path: &str, body: serde_json::Value) -> (u16, String) {
    let resp = reqwest::Client::new()
        .post(node.api_url().join(path).unwrap())
        .bearer_auth(node.token())
        .json(&body)
        .send()
        .await
        .unwrap();
    (resp.status().as_u16(), resp.text().await.unwrap())
}

async fn put_kv(node: &CorrosionNode, k: &str, v: &str) {
    let (status, body) = post(
        node,
        "v1/transactions",
        serde_json::json!([{"query": "INSERT INTO kv (k, v) VALUES (?, ?)", "params": [k, v]}]),
    )
    .await;
    assert_eq!(status, 200, "{body}");
}

async fn get_kv(node: &CorrosionNode, k: &str) -> Option<String> {
    let (status, body) = post(
        node,
        "v1/queries",
        serde_json::json!({"query": "SELECT v FROM kv WHERE k = ?", "params": [k]}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    body.lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|ev| {
            ev.get("row")
                .and_then(|r| r[1][0].as_str().map(str::to_string))
        })
}

/// Waits until `node` has `k`; returns how long it took.
async fn replicated(node: &CorrosionNode, k: &str, want: &str) -> Duration {
    let started = Instant::now();
    eventually(REPLICATION, Duration::from_millis(200), || async {
        match get_kv(node, k).await {
            Some(v) if v == want => Ok(()),
            other => Err(format!("{k} = {other:?}")),
        }
    })
    .await
    .unwrap_or_else(|e| panic!("{e}\n--- node log ---\n{}", node.logs()));
    started.elapsed()
}

#[tokio::test]
async fn post_quantum_mesh_replicates_and_both_nodes_pass_the_gate() {
    let bin = CorrosionBinary::locate_patched().unwrap();
    let policy = TransportPolicy::approved();
    let ca = mesh_ca();
    let a_files = node_files(&ca, "node-a", KeyKind::MlDsa65, policy_settings(&policy));
    let b_files = node_files(&ca, "node-b", KeyKind::MlDsa65, policy_settings(&policy));
    let a = CorrosionNode::start(&bin, options(&a_files.tls, vec![]))
        .await
        .unwrap();
    let b = CorrosionNode::start(&bin, options(&b_files.tls, vec![a.gossip_addr()]))
        .await
        .unwrap();

    put_kv(&a, "a-to-b", "over X25519MLKEM768 and ML-DSA-65").await;
    let took = replicated(&b, "a-to-b", "over X25519MLKEM768 and ML-DSA-65").await;
    println!("A -> B replicated in {took:?}");
    put_kv(&b, "b-to-a", "both directions").await;
    let took = replicated(&a, "b-to-a", "both directions").await;
    println!("B -> A replicated in {took:?}");

    // A hostile peer presents an ECDSA certificate signed by the mesh CA itself, ignoring the
    // server's CertificateRequest: the real node's verifier refuses its classical signature.
    let ecdsa_leaf = ca
        .issue_client("hostile", KeyKind::EcdsaP256, Validity::days(1))
        .unwrap();
    let hostile = Offer::policy(&policy, Some(ecdsa_leaf), vec![ca.certificate()])
        .insisting_on_client_certificate();
    let report = probe(a.gossip_addr(), LOOPBACK, &hostile, Duration::from_secs(10))
        .await
        .unwrap();
    println!(
        "hostile ECDSA client certificate signed by the mesh CA: {:?}",
        report.verdict
    );
    assert!(report.refused(), "{report:?}");

    let gate = Gate::new(policy);
    for (name, node) in [("A", &a), ("B", &b)] {
        let report = gate.verify(&node.config_path()).await.unwrap();
        println!("gate, node {name}:\n{report}");
        assert!(report.passed(), "node {name}:\n{report}");
        for required in [
            "an authorized peer negotiates the policy",
            "classical key exchange is refused",
            "classical authentication is refused",
            "a peer without a client certificate is refused",
            "a peer from an untrusted CA is refused",
            "a peer with a classical certificate is refused",
            "a classical-first offer cannot downgrade the key exchange",
            "session resumption is off",
        ] {
            assert!(
                report.check(required).is_some_and(|c| c.passed),
                "node {name} lacks a passing {required:?}:\n{report}"
            );
        }
    }
}

#[tokio::test]
async fn node_to_node_handshakes_on_the_wire_are_post_quantum_and_never_resume() {
    let bin = CorrosionBinary::locate_patched().unwrap();
    let policy = TransportPolicy::approved();
    let ca = mesh_ca();
    let a_files = node_files(&ca, "node-a", KeyKind::MlDsa65, policy_settings(&policy));
    let b_files = node_files(&ca, "node-b", KeyKind::MlDsa65, policy_settings(&policy));
    let a = CorrosionNode::start(&bin, options(&a_files.tls, vec![]))
        .await
        .unwrap();
    // B advertises the tap, so A reaches B through it.
    let tap = WireTap::start().await.unwrap();
    let mut b_options = options(&b_files.tls, vec![a.gossip_addr()]);
    b_options.external_addr_override = Some(tap.addr());
    let mut b = CorrosionNode::start(&bin, b_options).await.unwrap();
    tap.set_upstream(b.gossip_addr());

    put_kv(&a, "wire", "watched").await;
    replicated(&b, "wire", "watched").await;
    let handshakes = |tap: &WireTap| {
        tap.flows()
            .iter()
            .filter(|f| !f.server_hellos.is_empty())
            .count()
    };
    eventually(REPLICATION, Duration::from_millis(200), || async {
        match handshakes(&tap) {
            0 => Err("no handshake through the tap yet".to_string()),
            _ => Ok(()),
        }
    })
    .await
    .unwrap();

    // B restarts: A must reconnect with a full handshake.
    let before = handshakes(&tap);
    b.stop().await.unwrap();
    b.start_again().await.unwrap();
    put_kv(&a, "after-restart", "full handshake").await;
    if let Err(e) = eventually(REPLICATION, Duration::from_millis(200), || async {
        match get_kv(&b, "after-restart").await {
            Some(_) => Ok(()),
            None => Err("after-restart missing on B".to_string()),
        }
    })
    .await
    {
        panic!(
            "{e}\n--- tap ---\n{:#?}\n--- A ---\n{}\n--- B ---\n{}",
            tap.flows(),
            a.logs(),
            b.logs()
        );
    }
    eventually(REPLICATION, Duration::from_millis(200), || async {
        if handshakes(&tap) > before {
            Ok(())
        } else {
            Err("A has not reconnected through the tap".to_string())
        }
    })
    .await
    .unwrap();

    let flows = tap.flows();
    let mut checked = 0;
    for flow in flows.iter().filter(|f| !f.client_hellos.is_empty()) {
        println!("{flow:#?}");
        assert_eq!(flow.undecryptable_initial_packets, 0, "{flow:?}");
        assert_eq!(flow.zero_rtt_packets, 0, "{flow:?}");
        for hello in &flow.client_hellos {
            assert_eq!(
                hello.supported_groups,
                [NamedGroup::X25519MLKEM768],
                "{hello:?}"
            );
            assert_eq!(
                hello.key_share_groups,
                [NamedGroup::X25519MLKEM768],
                "{hello:?}"
            );
            assert_eq!(
                hello.signature_schemes,
                [SignatureScheme::ML_DSA_65],
                "{hello:?}"
            );
            assert_eq!(
                hello.supported_versions,
                [ProtocolVersion::TLSv1_3],
                "{hello:?}"
            );
            assert!(!hello.offers_psk, "resumption attempted: {hello:?}");
            assert!(!hello.offers_early_data, "early data attempted: {hello:?}");
        }
        for reply in &flow.server_hellos {
            assert!(!reply.retry_request, "{reply:?}");
            assert_eq!(
                reply.key_share_group,
                Some(NamedGroup::X25519MLKEM768),
                "{reply:?}"
            );
            assert_eq!(
                reply.selected_version,
                Some(ProtocolVersion::TLSv1_3),
                "{reply:?}"
            );
            assert!(!reply.psk_accepted, "{reply:?}");
            checked += 1;
        }
    }
    assert!(
        checked >= 2,
        "expected handshakes before and after the restart: {flows:#?}"
    );
}

#[tokio::test]
async fn classical_and_untrusted_nodes_cannot_join() {
    let patched = CorrosionBinary::locate_patched().unwrap();
    let stock = CorrosionBinary::locate().unwrap();
    let policy = TransportPolicy::approved();
    let ca = mesh_ca();
    let a_files = node_files(&ca, "node-a", KeyKind::MlDsa65, policy_settings(&policy));
    let b_files = node_files(&ca, "node-b", KeyKind::MlDsa65, policy_settings(&policy));
    let a = CorrosionNode::start(&patched, options(&a_files.tls, vec![]))
        .await
        .unwrap();
    let b = CorrosionNode::start(&patched, options(&b_files.tls, vec![a.gossip_addr()]))
        .await
        .unwrap();

    // C: stock Corrosion with classical certificates from its own CA.
    let classical_ca =
        CertificateAuthority::generate("classical", KeyKind::EcdsaP256, Validity::days(1)).unwrap();
    let c_files = node_files(
        &classical_ca,
        "node-c",
        KeyKind::EcdsaP256,
        TlsPolicySettings::default(),
    );
    let c = CorrosionNode::start(&stock, options(&c_files.tls, vec![a.gossip_addr()]))
        .await
        .unwrap();
    // D: the post-quantum build with the policy, but certificates from an untrusted ML-DSA CA.
    let rogue_ca =
        CertificateAuthority::generate("rogue", KeyKind::MlDsa65, Validity::days(1)).unwrap();
    let d_files = node_files(
        &rogue_ca,
        "node-d",
        KeyKind::MlDsa65,
        policy_settings(&policy),
    );
    let d = CorrosionNode::start(&patched, options(&d_files.tls, vec![a.gossip_addr()]))
        .await
        .unwrap();

    put_kv(&a, "members-only", "secret").await;
    let took = replicated(&b, "members-only", "secret").await;
    put_kv(&c, "from-c", "classical").await;
    put_kv(&d, "from-d", "untrusted").await;
    // Give C and D far longer than B needed.
    let wait = (took * 5).max(Duration::from_secs(15));
    tokio::time::sleep(wait).await;
    assert_eq!(
        get_kv(&c, "members-only").await,
        None,
        "classical node joined"
    );
    assert_eq!(
        get_kv(&d, "members-only").await,
        None,
        "untrusted node joined"
    );
    assert_eq!(get_kv(&a, "from-c").await, None);
    assert_eq!(get_kv(&a, "from-d").await, None);
    assert_eq!(get_kv(&b, "from-c").await, None);
    assert_eq!(get_kv(&b, "from-d").await, None);
    println!("B replicated in {took:?}; C and D still isolated after {wait:?}");
}

#[tokio::test]
async fn stock_corrosion_negotiates_classical_and_ignores_the_policy_settings() {
    let stock = CorrosionBinary::locate().unwrap();
    let policy = TransportPolicy::approved();
    let ca =
        CertificateAuthority::generate("classical", KeyKind::EcdsaP256, Validity::days(1)).unwrap();
    // The policy settings are written; v1.0.0 ignores keys it does not know.
    let files = node_files(&ca, "stock", KeyKind::EcdsaP256, policy_settings(&policy));
    let node = CorrosionNode::start(&stock, options(&files.tls, vec![]))
        .await
        .unwrap();
    let classical = Offer {
        kx_groups: CLASSICAL_KX_GROUPS.to_vec(),
        signature_schemes: CLASSICAL_SIGNATURE_SCHEMES.to_vec(),
        client_identity: Some(files.client.clone()),
        server_roots: vec![ca.certificate()],
        insist_on_client_certificate: false,
    };
    let report = probe(
        node.gossip_addr(),
        LOOPBACK,
        &classical,
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    println!("stock v1.0.0, classical client: {report:?}");
    assert!(report.accepted(), "{report:?}");
    assert_eq!(report.negotiated.kx_group, Some(NamedGroup::X25519));

    // ring has no ML-KEM: an X25519MLKEM768-only client finds no common group.
    let report = probe(
        node.gossip_addr(),
        LOOPBACK,
        &classical
            .clone()
            .with_kx_groups(&[NamedGroup::X25519MLKEM768]),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    println!("stock v1.0.0, post-quantum-only client: {report:?}");
    assert!(report.refused(), "{report:?}");

    let report = Gate::new(policy).verify(&node.config_path()).await.unwrap();
    println!("gate, stock node:\n{report}");
    assert!(!report.passed());
    assert!(
        report
            .failures()
            .any(|c| c.name == "server certificate is the policy's"),
        "{report}"
    );
}

#[tokio::test]
async fn stock_corrosion_cannot_load_ml_dsa_certificates() {
    let stock = CorrosionBinary::locate().unwrap();
    let ca = mesh_ca();
    let files = node_files(&ca, "stock", KeyKind::MlDsa65, TlsPolicySettings::default());
    match CorrosionNode::start(&stock, options(&files.tls, vec![])).await {
        Err(TestkitError::Startup { reason, log }) => {
            println!("stock v1.0.0 with ML-DSA-65 certificates: {reason}\n{log}");
        }
        Err(other) => panic!("unexpected error: {other}"),
        Ok(node) => panic!(
            "stock Corrosion started with ML-DSA certificates:\n{}",
            node.logs()
        ),
    }
}

#[tokio::test]
async fn post_quantum_build_refuses_unknown_algorithm_names() {
    let bin = CorrosionBinary::locate_patched().unwrap();
    let ca = mesh_ca();
    let settings = TlsPolicySettings {
        kx_groups: Some(vec!["X25519Kyber768Draft00".into()]),
        ..policy_settings(&TransportPolicy::approved())
    };
    let files = node_files(&ca, "typo", KeyKind::MlDsa65, settings);
    match CorrosionNode::start(&bin, options(&files.tls, vec![])).await {
        Err(TestkitError::Startup { log, .. }) => {
            assert!(
                log.contains("unsupported gossip.tls.kx_groups entry"),
                "{log}"
            );
        }
        Err(other) => panic!("unexpected error: {other}"),
        Ok(node) => panic!("started with an unknown group:\n{}", node.logs()),
    }
}

#[tokio::test]
async fn revoked_peer_cannot_replicate_or_handshake() {
    let patched = CorrosionBinary::locate_patched().unwrap();
    let policy = TransportPolicy::approved();
    let ca = mesh_ca();
    let b_files = node_files(&ca, "node-b", KeyKind::MlDsa65, policy_settings(&policy));
    // Revoking a node revokes both of its certificates.
    let b_server = Identity::from_files(&b_files.tls.cert_file, &b_files.tls.key_file).unwrap();
    let revoked = vec![
        inspect(&b_files.client.chain()[0]).unwrap().serial,
        inspect(&b_server.chain()[0]).unwrap().serial,
    ];
    let crl_dir = tempfile::tempdir().unwrap();
    let crl = crl_dir.path().join("crl.pem");
    std::fs::write(&crl, ca.crl(1, &revoked, Validity::days(1)).unwrap()).unwrap();
    let with_crl = TlsPolicySettings {
        crl_file: Some(crl.clone()),
        ..policy_settings(&policy)
    };
    let a_files = node_files(&ca, "node-a", KeyKind::MlDsa65, with_crl.clone());
    let c_files = node_files(&ca, "node-c", KeyKind::MlDsa65, with_crl);

    let a = CorrosionNode::start(&patched, options(&a_files.tls, vec![]))
        .await
        .unwrap();
    let c = CorrosionNode::start(&patched, options(&c_files.tls, vec![a.gossip_addr()]))
        .await
        .unwrap();
    let b = CorrosionNode::start(&patched, options(&b_files.tls, vec![a.gossip_addr()]))
        .await
        .unwrap();

    // The members holding the CRL replicate with each other.
    put_kv(&a, "members-only", "secret").await;
    let took = replicated(&c, "members-only", "secret").await;
    put_kv(&b, "from-revoked", "forged").await;
    let wait = (took * 5).max(Duration::from_secs(15));
    tokio::time::sleep(wait).await;
    assert_eq!(
        get_kv(&b, "members-only").await,
        None,
        "revoked node joined"
    );
    assert_eq!(get_kv(&a, "from-revoked").await, None);
    assert_eq!(get_kv(&c, "from-revoked").await, None);

    // The handshake itself is refused, with the policy's algorithms otherwise satisfied.
    let revoked_offer = Offer::policy(
        &policy,
        Some(b_files.client.clone()),
        vec![ca.certificate()],
    );
    let report = probe(
        a.gossip_addr(),
        LOOPBACK,
        &revoked_offer,
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert!(
        matches!(report.verdict, Verdict::Refused(_)),
        "{:?}",
        report.verdict
    );
    let member_offer = Offer::policy(
        &policy,
        Some(c_files.client.clone()),
        vec![ca.certificate()],
    );
    let report = probe(
        a.gossip_addr(),
        LOOPBACK,
        &member_offer,
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert!(report.accepted(), "{:?}", report.verdict);
    println!("C replicated in {took:?}; revoked B still isolated after {wait:?}");
}
