//! mTLS material produced by Corrosion's own `corrosion tls` commands, so tests exercise the
//! certificates operators will use (one IP SAN per server certificate).

use crate::{CorrosionBinary, NodeTls, TestkitError};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
pub struct TlsServerCert {
    pub ip: IpAddr,
    pub cert: PathBuf,
    pub key: PathBuf,
}

#[derive(Clone, Debug)]
pub struct TlsMaterial {
    pub ca_cert: PathBuf,
    pub ca_key: PathBuf,
    pub servers: Vec<TlsServerCert>,
    pub client_cert: PathBuf,
    pub client_key: PathBuf,
}

impl TlsMaterial {
    /// TLS settings for the node whose server certificate is `servers[i]`.
    pub fn node_tls(&self, i: usize, with_client_cert: bool) -> Option<NodeTls> {
        let s = self.servers.get(i)?;
        Some(NodeTls {
            cert_file: s.cert.clone(),
            key_file: s.key.clone(),
            ca_file: self.ca_cert.clone(),
            client: with_client_cert.then(|| (self.client_cert.clone(), self.client_key.clone())),
            policy: Default::default(),
        })
    }
}

fn run(bin: &CorrosionBinary, dir: &Path, args: &[&str]) -> Result<(), TestkitError> {
    let out = Command::new(bin.path())
        .args(args)
        .current_dir(dir)
        .env_clear()
        .output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(TestkitError::Tls(format!(
            "corrosion {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr)
        )))
    }
}

pub fn generate(
    bin: &CorrosionBinary,
    ips: &[IpAddr],
    out: &Path,
) -> Result<TlsMaterial, TestkitError> {
    std::fs::create_dir_all(out)?;
    run(bin, out, &["tls", "ca", "generate"])?;
    let ca_cert = out.join("ca_cert.pem");
    let ca_key = out.join("ca_key.pem");
    let ca_args = |extra: Vec<String>| -> Vec<String> {
        let mut v = extra;
        v.extend([
            "--ca-key".into(),
            ca_key.display().to_string(),
            "--ca-cert".into(),
            ca_cert.display().to_string(),
        ]);
        v
    };
    let mut servers = Vec::new();
    for (i, ip) in ips.iter().enumerate() {
        let dir = out.join(format!("server-{i}"));
        std::fs::create_dir_all(&dir)?;
        let args = ca_args(vec![
            "tls".into(),
            "server".into(),
            "generate".into(),
            ip.to_string(),
        ]);
        run(
            bin,
            &dir,
            &args.iter().map(String::as_str).collect::<Vec<_>>(),
        )?;
        servers.push(TlsServerCert {
            ip: *ip,
            cert: dir.join("server_cert.pem"),
            key: dir.join("server_key.pem"),
        });
    }
    let client_dir = out.join("client");
    std::fs::create_dir_all(&client_dir)?;
    let args = ca_args(vec!["tls".into(), "client".into(), "generate".into()]);
    run(
        bin,
        &client_dir,
        &args.iter().map(String::as_str).collect::<Vec<_>>(),
    )?;
    Ok(TlsMaterial {
        ca_cert,
        ca_key,
        servers,
        client_cert: client_dir.join("client_cert.pem"),
        client_key: client_dir.join("client_key.pem"),
    })
}
