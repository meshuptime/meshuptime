//! CSRF tokens bound to the session: `base64url(HMAC-SHA256(key = session token,
//! "meshuptime csrf v1"))`. The server recomputes it from the presented cookie, so nothing
//! extra is stored; another site can neither read nor forge it.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

const LABEL: &[u8] = b"meshuptime csrf v1";

/// The CSRF token for a session (43 characters).
pub fn csrf_token(session_token: &str) -> String {
    let mac = <Hmac<Sha256> as KeyInit>::new_from_slice(session_token.as_bytes()).map(|mut m| {
        m.update(LABEL);
        m.finalize().into_bytes()
    });
    match mac {
        Ok(bytes) => URL_SAFE_NO_PAD.encode(bytes),
        // HMAC accepts keys of any length; this arm is unreachable.
        Err(_) => String::new(),
    }
}

/// Constant-time check of a presented CSRF token.
pub fn verify(session_token: &str, presented: &str) -> bool {
    let expected = csrf_token(session_token);
    !expected.is_empty() && bool::from(expected.as_bytes().ct_eq(presented.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csrf_is_deterministic_per_session() {
        let a = "mus_session_a";
        let b = "mus_session_b";
        assert_eq!(csrf_token(a), csrf_token(a));
        assert_ne!(csrf_token(a), csrf_token(b));
        assert_eq!(csrf_token(a).len(), 43);
        assert!(verify(a, &csrf_token(a)));
        assert!(!verify(a, &csrf_token(b)));
        assert!(!verify(a, ""));
        assert!(!verify(a, &format!("{}x", csrf_token(a))));
    }
}
