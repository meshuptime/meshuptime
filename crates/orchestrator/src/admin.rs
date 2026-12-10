//! A client for Corrosion's admin socket: length-prefixed JSON frames (a 4-byte big-endian
//! length, then the JSON), as `corrosion` itself speaks it. Only two commands are used, both
//! supported by v1.0.0: `cluster members` (read-only inspection) and `cluster rejoin`.

use serde::Deserialize;
use serde_json::Value;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::UnixStream;

const MAX_FRAME: u32 = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("admin socket {path}: {message}")]
    Io { path: String, message: String },
    #[error("corrosion refused the command: {0}")]
    Refused(String),
    #[error("unexpected admin answer: {0}")]
    Protocol(String),
    #[error("the admin socket did not answer within {0:?}")]
    Timeout(Duration),
}

/// A SWIM member as Corrosion sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    pub actor_id: String,
    pub addr: SocketAddr,
    pub cluster_id: u64,
    /// Corrosion's ring for this member (`None` before it measured one).
    pub ring: Option<u64>,
}

#[derive(Deserialize)]
struct MemberWire {
    id: Value,
    state: StateWire,
}

#[derive(Deserialize)]
struct StateWire {
    addr: SocketAddr,
    #[serde(default)]
    cluster_id: u64,
    #[serde(default)]
    ring: Option<u64>,
}

async fn exchange(
    path: &Path,
    command: &Value,
    timeout: Duration,
) -> Result<Vec<Value>, AdminError> {
    tokio::time::timeout(timeout, exchange_inner(path, command))
        .await
        .map_err(|_| AdminError::Timeout(timeout))?
}

async fn exchange_inner(path: &Path, command: &Value) -> Result<Vec<Value>, AdminError> {
    let io = |e: std::io::Error| AdminError::Io {
        path: path.display().to_string(),
        message: e.to_string(),
    };
    let mut stream = UnixStream::connect(path).await.map_err(io)?;
    let body = serde_json::to_vec(command).map_err(|e| AdminError::Protocol(e.to_string()))?;
    let len =
        u32::try_from(body.len()).map_err(|_| AdminError::Protocol("command too large".into()))?;
    stream.write_all(&len.to_be_bytes()).await.map_err(io)?;
    stream.write_all(&body).await.map_err(io)?;
    let mut values = Vec::new();
    loop {
        let len = stream.read_u32().await.map_err(io)?;
        if len > MAX_FRAME {
            return Err(AdminError::Protocol(format!("frame of {len} bytes")));
        }
        let mut frame = vec![0u8; len as usize];
        stream.read_exact(&mut frame).await.map_err(io)?;
        let response: Value =
            serde_json::from_slice(&frame).map_err(|e| AdminError::Protocol(e.to_string()))?;
        match &response {
            Value::String(s) if s == "Success" => return Ok(values),
            Value::Object(map) => {
                if let Some(json) = map.get("Json") {
                    values.push(json.clone());
                } else if let Some(error) = map.get("Error") {
                    let message = error
                        .get("msg")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error");
                    return Err(AdminError::Refused(message.to_string()));
                } else if !map.contains_key("Log") {
                    return Err(AdminError::Protocol(response.to_string()));
                }
            }
            other => return Err(AdminError::Protocol(other.to_string())),
        }
    }
}

/// Every member Corrosion currently knows, itself excluded.
pub async fn members(path: &Path, timeout: Duration) -> Result<Vec<Member>, AdminError> {
    let values = exchange(path, &serde_json::json!({"Cluster": "Members"}), timeout).await?;
    let mut members = Vec::new();
    for value in values {
        let wire: MemberWire =
            serde_json::from_value(value).map_err(|e| AdminError::Protocol(e.to_string()))?;
        members.push(Member {
            actor_id: match wire.id {
                Value::String(s) => s,
                other => other.to_string(),
            },
            addr: wire.state.addr,
            cluster_id: wire.state.cluster_id,
            ring: wire.state.ring,
        });
    }
    members.sort_by(|a, b| a.actor_id.cmp(&b.actor_id));
    Ok(members)
}

/// Asks Corrosion to rejoin the cluster with a renewed SWIM identity.
pub async fn rejoin(path: &Path, timeout: Duration) -> Result<(), AdminError> {
    exchange(path, &serde_json::json!({"Cluster": "Rejoin"}), timeout)
        .await
        .map(|_| ())
}

/// Checks the admin socket answers.
pub async fn ping(path: &Path, timeout: Duration) -> Result<(), AdminError> {
    exchange(path, &serde_json::json!("Ping"), timeout)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    /// A fake admin socket that answers one command with `frames`.
    async fn fake(
        frames: Vec<Value>,
    ) -> (
        tempfile::TempDir,
        std::path::PathBuf,
        tokio::task::JoinHandle<Value>,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("admin.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let len = stream.read_u32().await.unwrap();
            let mut buf = vec![0u8; len as usize];
            stream.read_exact(&mut buf).await.unwrap();
            for frame in frames {
                let body = serde_json::to_vec(&frame).unwrap();
                stream
                    .write_all(&(body.len() as u32).to_be_bytes())
                    .await
                    .unwrap();
                stream.write_all(&body).await.unwrap();
            }
            serde_json::from_slice(&buf).unwrap()
        });
        (dir, path, handle)
    }

    #[tokio::test]
    async fn members_reads_json_frames_until_success() {
        let (_dir, path, handle) = fake(vec![
            serde_json::json!({"Log": {"level": "debug", "msg": "gathering members", "ts": "x"}}),
            serde_json::json!({"Json": {"id": "b2", "state": {"addr": "127.0.0.1:8788", "ts": 1, "cluster_id": 0, "ring": 0}, "rtts": [1]}}),
            serde_json::json!({"Json": {"id": "a1", "state": {"addr": "127.0.0.1:8787", "ts": 1, "cluster_id": 0}, "rtts": null}}),
            serde_json::json!("Success"),
        ])
        .await;
        let found = members(&path, Duration::from_secs(5)).await.unwrap();
        assert_eq!(
            handle.await.unwrap(),
            serde_json::json!({"Cluster": "Members"})
        );
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].actor_id, "a1");
        assert_eq!(found[0].addr, "127.0.0.1:8787".parse().unwrap());
        assert_eq!(found[1].ring, Some(0));
    }

    #[tokio::test]
    async fn errors_and_silence_are_reported() {
        let (_dir, path, _h) = fake(vec![serde_json::json!({"Error": {"msg": "no"}})]).await;
        assert!(matches!(
            rejoin(&path, Duration::from_secs(5)).await,
            Err(AdminError::Refused(m)) if m == "no"
        ));
        let (_dir, path, _h) = fake(vec![]).await;
        assert!(ping(&path, Duration::from_secs(5)).await.is_err());
        assert!(matches!(
            ping(Path::new("/nonexistent/admin.sock"), Duration::from_secs(1)).await,
            Err(AdminError::Io { .. })
        ));
    }
}
