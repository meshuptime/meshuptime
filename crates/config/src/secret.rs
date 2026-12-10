//! Secrets are read from files (Docker secrets, mounted files), never from environment
//! variables or command lines, which leak via `docker inspect` and `ps`.

use crate::ConfigError;
use secrecy::SecretString;
use std::path::Path;

/// Read a secret, trimming surrounding ASCII whitespace (secret files usually end with a
/// newline). Rejects empty values and values shorter than `min_len` bytes.
pub fn read_secret_file(path: &Path, min_len: usize) -> Result<SecretString, ConfigError> {
    let err = |reason: String| ConfigError::Secret {
        path: path.display().to_string(),
        reason,
    };
    let raw = std::fs::read_to_string(path).map_err(|e| err(format!("cannot read: {e}")))?;
    let value = raw.trim_matches(|c: char| c.is_ascii_whitespace());
    if value.is_empty() {
        return Err(err("file is empty".to_string()));
    }
    if value.len() < min_len {
        return Err(err(format!(
            "secret is {} bytes; at least {min_len} required",
            value.len()
        )));
    }
    warn_if_world_readable(path);
    Ok(SecretString::from(value.to_string()))
}

#[cfg(unix)]
fn warn_if_world_readable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Ok(meta) = std::fs::metadata(path)
        && meta.permissions().mode() & 0o004 != 0
    {
        tracing::warn!(path = %path.display(), "secret file is world-readable; prefer mode 0400");
    }
}

#[cfg(not(unix))]
fn warn_if_world_readable(_path: &Path) {}
