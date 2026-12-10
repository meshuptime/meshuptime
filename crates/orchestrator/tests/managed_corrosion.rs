#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The CorrosionManager and the supervisor against the real post-quantum Corrosion build
//! (`cargo xtask corrosion build-patched` first): start, health, the endpoint gate, crash
//! reporting, adoption after a Rust restart, replacement of an outdated agent, and the admin
//! socket's view of the cluster.

use meshuptime_orchestrator::corrosion::{
    CorrosionFiles, CorrosionManager, CorrosionTls, Desired, config_sha256, render,
};
use meshuptime_orchestrator::identity_uri;
use meshuptime_orchestrator::supervisor::{AgentStatus, Started, Supervisor};
use meshuptime_pqtls::gate::Endpoint;
use meshuptime_pqtls::pki::{
    CertificateAuthority, EndEntitySpec, Identity, KeyKind, NodeKey, Validity,
};
use meshuptime_pqtls::policy::TransportPolicy;
use meshuptime_testkit::{CorrosionBinary, eventually, repo_root};
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::time::Duration;
use uuid::Uuid;

fn free_udp() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn free_tcp() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// A managed node's files, desired configuration and identity; dropping it kills its agent.
struct Node {
    _dir: tempfile::TempDir,
    files: CorrosionFiles,
    manager: CorrosionManager,
    desired: Desired,
    identity: Identity,
    ca: rustls::pki_types::CertificateDer<'static>,
    pids: Vec<u32>,
}

impl Drop for Node {
    fn drop(&mut self) {
        for pid in &self.pids {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stderr(std::process::Stdio::null())
                .status();
            let _ = std::fs::remove_file(
                repo_root()
                    .join("target/testkit-pids")
                    .join(pid.to_string()),
            );
        }
    }
}

impl Node {
    fn new(ca: &CertificateAuthority, bootstrap: Vec<String>) -> Node {
        let dir = tempfile::tempdir().unwrap();
        let files = CorrosionFiles::new(dir.path());
        let tls = dir.path().join("mesh/tls");
        std::fs::create_dir_all(&tls).unwrap();
        ca.write_certificate(&tls.join("ca.pem")).unwrap();
        let key = NodeKey::generate().unwrap();
        let issued = ca
            .issue_node(
                key.spki_der(),
                &EndEntitySpec {
                    common_name: "node".into(),
                    ips: vec!["127.0.0.1".parse().unwrap()],
                    dns_names: vec![],
                    uris: vec![
                        identity_uri::node(Uuid::now_v7()),
                        identity_uri::cluster(Uuid::now_v7()),
                    ],
                    server_auth: true,
                    client_auth: true,
                },
                Validity::days(1),
            )
            .unwrap();
        std::fs::write(tls.join("node.pem"), &issued.pem).unwrap();
        std::fs::write(tls.join("node.key"), key.key_pem()).unwrap();
        let gossip: SocketAddr = format!("127.0.0.1:{}", free_udp()).parse().unwrap();
        let api: SocketAddr = format!("127.0.0.1:{}", free_tcp()).parse().unwrap();
        let token = Uuid::now_v7().simple().to_string();
        let policy = TransportPolicy::approved();
        let desired = Desired {
            schema_dir: repo_root().join("schemas/corrosion"),
            gossip_bind: gossip,
            gossip_advertise: gossip,
            bootstrap,
            tls: CorrosionTls::for_policy(
                &policy,
                tls.join("node.pem"),
                tls.join("node.key"),
                tls.join("ca.pem"),
                None,
            ),
            api_addr: api,
            api_token: token.clone(),
            credentials: "test".into(),
        };
        let manager = CorrosionManager::new(files.clone(), policy, api, &token).unwrap();
        Node {
            identity: Identity::from_pem(&issued.pem, key.key_pem()).unwrap(),
            ca: ca.certificate(),
            _dir: dir,
            files,
            manager,
            desired,
            pids: Vec::new(),
        }
    }

    fn supervisor(&self) -> Supervisor {
        Supervisor::new(
            CorrosionBinary::locate_patched()
                .unwrap()
                .path()
                .to_path_buf(),
            self.files.clone(),
        )
    }

    /// Writes the desired configuration; returns its hash.
    fn apply(&self) -> String {
        let text = render(&self.files, &self.desired);
        self.manager.apply(&text).unwrap();
        config_sha256(&text)
    }

    fn track(&mut self, started: Started) -> u32 {
        let pid = started.pid();
        if !self.pids.contains(&pid) {
            self.pids.push(pid);
            let dir = repo_root().join("target/testkit-pids");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(pid.to_string()), "orchestrator test").unwrap();
        }
        pid
    }

    async fn healthy(&self) {
        let result = eventually(
            Duration::from_secs(60),
            Duration::from_millis(200),
            || async {
                match self.manager.health().await {
                    Ok(h) if h.db_ok => Ok(()),
                    Ok(h) => Err(format!("{h:?}")),
                    Err(e) => Err(e.to_string()),
                }
            },
        )
        .await;
        if let Err(e) = result {
            panic!(
                "{e}\n--- log ---\n{}",
                std::fs::read_to_string(self.files.log()).unwrap_or_default()
            );
        }
    }

    fn endpoint(&self) -> Endpoint {
        Endpoint {
            addr: self.desired.gossip_advertise,
            server_name: "127.0.0.1".into(),
            client_identity: self.identity.clone(),
            trust_roots: vec![self.ca.clone()],
        }
    }
}

fn mesh_ca() -> CertificateAuthority {
    CertificateAuthority::generate("managed", KeyKind::MlDsa65, Validity::days(1)).unwrap()
}

fn alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[tokio::test]
async fn managed_agent_starts_reports_health_and_passes_the_endpoint_gate() {
    let ca = mesh_ca();
    let mut node = Node::new(&ca, vec![]);
    let sha = node.apply();
    let supervisor = node.supervisor();
    let started = supervisor.start(&sha).await.unwrap();
    assert!(matches!(started, Started::Spawned(_)));
    node.track(started);
    node.healthy().await;
    let report = node
        .manager
        .verify_endpoint(&node.endpoint())
        .await
        .unwrap();
    assert!(report.passed(), "{report}");
    // Starting again with the same configuration keeps the running agent.
    assert_eq!(
        supervisor.start(&sha).await.unwrap(),
        Started::AlreadyRunning(started.pid())
    );
    supervisor.stop(Duration::from_secs(10)).await.unwrap();
    assert!(!alive(started.pid()));
    assert_eq!(supervisor.status(), AgentStatus::Stopped);
}

#[tokio::test]
async fn a_crashed_agent_is_reported_and_restarts_with_its_data() {
    let ca = mesh_ca();
    let mut node = Node::new(&ca, vec![]);
    let sha = node.apply();
    let supervisor = node.supervisor();
    let mut status = supervisor.subscribe();
    let first = node.track(supervisor.start(&sha).await.unwrap());
    node.healthy().await;
    std::process::Command::new("kill")
        .args(["-9", &first.to_string()])
        .status()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if matches!(*status.borrow_and_update(), AgentStatus::Exited { .. }) {
                break;
            }
            status.changed().await.unwrap();
        }
    })
    .await
    .expect("the exit was not reported");
    let second = node.track(supervisor.start(&sha).await.unwrap());
    assert_ne!(first, second);
    node.healthy().await;
    assert!(node.files.db().exists(), "the database file was kept");
    supervisor.stop(Duration::from_secs(10)).await.unwrap();
}

#[tokio::test]
async fn adopts_the_running_agent_after_the_rust_process_restarts() {
    let ca = mesh_ca();
    let mut node = Node::new(&ca, vec![]);
    let sha = node.apply();
    let pid = {
        let first = node.supervisor();
        let pid = node.track(first.start(&sha).await.unwrap());
        node.healthy().await;
        // The first supervisor goes away (the Rust process crashed): the agent keeps running.
        pid
    };
    assert!(alive(pid));
    let second = node.supervisor();
    assert_eq!(second.start(&sha).await.unwrap(), Started::Adopted(pid));
    assert_eq!(second.status(), AgentStatus::Running { pid, adopted: true });
    node.healthy().await;
    second.stop(Duration::from_secs(10)).await.unwrap();
    assert!(!alive(pid));
}

#[tokio::test]
async fn an_agent_running_an_older_configuration_is_replaced() {
    let ca = mesh_ca();
    let mut node = Node::new(&ca, vec![]);
    let old_sha = node.apply();
    let old = node.track(node.supervisor().start(&old_sha).await.unwrap());
    node.healthy().await;
    node.desired.bootstrap = vec!["127.0.0.1:9".into()];
    let new_sha = node.apply();
    assert_ne!(old_sha, new_sha);
    let supervisor = node.supervisor();
    let started = supervisor.start(&new_sha).await.unwrap();
    let new = node.track(started);
    assert!(matches!(started, Started::Spawned(_)));
    assert!(!alive(old), "the outdated agent still runs");
    assert_ne!(old, new);
    node.healthy().await;
    supervisor.stop(Duration::from_secs(10)).await.unwrap();
}

#[tokio::test]
async fn members_and_rejoin_go_through_the_admin_socket() {
    let ca = mesh_ca();
    let mut a = Node::new(&ca, vec![]);
    let a_sha = a.apply();
    let a_sup = a.supervisor();
    a.track(a_sup.start(&a_sha).await.unwrap());
    a.healthy().await;
    let mut b = Node::new(&ca, vec![a.desired.gossip_advertise.to_string()]);
    let b_sha = b.apply();
    let b_sup = b.supervisor();
    b.track(b_sup.start(&b_sha).await.unwrap());
    b.healthy().await;
    let b_gossip = b.desired.gossip_advertise;
    eventually(
        Duration::from_secs(60),
        Duration::from_millis(250),
        || async {
            let members = a.manager.members().await.map_err(|e| e.to_string())?;
            if members.iter().any(|m| m.addr == b_gossip) {
                Ok(())
            } else {
                Err(format!("{members:?}"))
            }
        },
    )
    .await
    .unwrap();
    b.manager.rejoin().await.unwrap();
    a_sup.stop(Duration::from_secs(10)).await.unwrap();
    b_sup.stop(Duration::from_secs(10)).await.unwrap();
    // Nothing answers once the agent is gone.
    assert!(a.manager.members().await.is_err());
}

#[tokio::test]
async fn a_pidfile_naming_another_process_is_never_adopted_or_killed() {
    let ca = mesh_ca();
    let mut node = Node::new(&ca, vec![]);
    let sha = node.apply();
    // A stale pidfile whose pid now belongs to an unrelated process (here: a sleeper).
    let mut stranger = std::process::Command::new("sleep")
        .arg("60")
        .spawn()
        .unwrap();
    std::fs::write(
        node.files.pidfile(),
        format!("{{\"pid\":{},\"config_sha256\":\"{sha}\"}}", stranger.id()),
    )
    .unwrap();
    let supervisor = node.supervisor();
    let started = supervisor.start(&sha).await.unwrap();
    node.track(started);
    assert!(matches!(started, Started::Spawned(_)), "{started:?}");
    assert!(alive(stranger.id()), "an unrelated process was killed");
    node.healthy().await;
    supervisor.stop(Duration::from_secs(10)).await.unwrap();
    assert!(alive(stranger.id()));
    stranger.kill().unwrap();
    let _ = stranger.wait();
}
