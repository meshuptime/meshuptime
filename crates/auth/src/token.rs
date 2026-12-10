//! Credential token strings: `mu{s|t|e|c|b}_<credential id: 32 hex>_<secret: 43 base64url>`
//! (80 characters). The credential id makes lookup a primary-key read; only the SHA-256 of
//! the whole string is stored. The prefixes let secret scanners recognise leaked tokens. A
//! user-defined bootstrap secret has no such shape (and may not start with a prefix,
//! [`token_prefix`]): its id is derived from it ([`bootstrap_credential_id`]).

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use meshuptime_domain::auth::{CredentialKind, TokenHash};
use meshuptime_domain::ids::CredentialId;
use secrecy::SecretString;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub const TOKEN_LEN: usize = 80;
const SECRET_BYTES: usize = 32;
const SECRET_CHARS: usize = 43;

/// A freshly minted token. The plaintext is handed to the client exactly once.
pub struct IssuedToken {
    pub plaintext: SecretString,
    pub credential_id: CredentialId,
    pub hash: TokenHash,
}

impl std::fmt::Debug for IssuedToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IssuedToken")
            .field("credential_id", &self.credential_id)
            .finish_non_exhaustive()
    }
}

/// Mints a token for `credential_id` with 32 bytes from the thread CSPRNG.
pub fn issue(kind: CredentialKind, credential_id: CredentialId) -> IssuedToken {
    let mut secret = [0u8; SECRET_BYTES];
    rand::fill(&mut secret);
    let plaintext = format!(
        "{}_{}_{}",
        kind.prefix(),
        credential_id.as_uuid().simple(),
        URL_SAFE_NO_PAD.encode(secret)
    );
    let hash = hash(&plaintext);
    IssuedToken {
        plaintext: SecretString::from(plaintext),
        credential_id,
        hash,
    }
}

/// What the token string itself says; its secret is checked against the stored hash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ParsedToken {
    pub kind: CredentialKind,
    pub credential_id: CredentialId,
}

/// Strict shape check; `None` for anything that is not exactly a token this build issues.
pub fn parse(s: &str) -> Option<ParsedToken> {
    let b = s.as_bytes();
    if b.len() != TOKEN_LEN || b[3] != b'_' || b[36] != b'_' {
        return None;
    }
    let kind = CredentialKind::ALL
        .into_iter()
        .find(|k| k.prefix().as_bytes() == &b[..3])?;
    let id_hex = &s[4..36];
    if !id_hex
        .bytes()
        .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    {
        return None;
    }
    let secret = &s[37..];
    if secret.len() != SECRET_CHARS
        || !secret
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return None;
    }
    let credential_id = CredentialId::from_uuid(Uuid::parse_str(id_hex).ok()?);
    Some(ParsedToken {
        kind,
        credential_id,
    })
}

/// The kind whose prefix `s` starts with (`mus_`, `mut_`, `mue_`, `muc_`, `mub_`), whether or
/// not the rest is a well-formed token. Such a string is only ever checked as a token of that
/// kind: it is never a user-defined bootstrap secret.
pub fn token_prefix(s: &str) -> Option<CredentialKind> {
    CredentialKind::ALL.into_iter().find(|k| {
        s.strip_prefix(k.prefix())
            .is_some_and(|rest| rest.starts_with('_'))
    })
}

/// The shortest user-defined bootstrap secret: a shorter file stops startup, and a shorter
/// bearer is never looked up as one.
pub const BOOTSTRAP_TOKEN_MIN_BYTES: usize = 32;

/// Domain separation for [`bootstrap_credential_id`]: the id is never the stored hash.
const BOOTSTRAP_ID_TAG: &[u8] = b"meshuptime-bootstrap-v1:";

/// The credential id of a user-defined bootstrap secret (`auth.bootstrap_token_file`): the
/// first 16 bytes of SHA-256 over `meshuptime-bootstrap-v1:` followed by the secret, as a
/// version 8 (custom) UUID. Such a secret carries no id of its own, so every node derives the
/// same one from the same file, and authentication finds the row by primary key. Changing
/// this derivation orphans every stored file token.
pub fn bootstrap_credential_id(secret: &str) -> CredentialId {
    let digest = Sha256::new()
        .chain_update(BOOTSTRAP_ID_TAG)
        .chain_update(secret.as_bytes())
        .finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    CredentialId::from_uuid(uuid::Builder::from_custom_bytes(bytes).into_uuid())
}

/// Lowercase hex SHA-256 of the whole token string (what Corrosion stores).
pub fn hash(token: &str) -> TokenHash {
    TokenHash::from_digest(Sha256::digest(token.as_bytes()).into())
}

/// Constant-time comparison of `token`'s hash with the stored one.
pub fn matches(token: &str, expected: &TokenHash) -> bool {
    hash(token)
        .as_str()
        .as_bytes()
        .ct_eq(expected.as_str().as_bytes())
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_domain::auth::CredentialKind;
    use meshuptime_domain::ids::CredentialId;
    use secrecy::ExposeSecret;
    use uuid::Uuid;

    fn id(n: u128) -> CredentialId {
        CredentialId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn issued_tokens_parse_and_match() {
        let t = issue(CredentialKind::ApiToken, id(0x0190_f3a0));
        let s = t.plaintext.expose_secret();
        assert!(s.starts_with("mut_"), "{s}");
        assert_eq!(s.len(), 80);
        let parsed = parse(s).unwrap();
        assert_eq!(parsed.kind, CredentialKind::ApiToken);
        assert_eq!(parsed.credential_id, id(0x0190_f3a0));
        assert_eq!(t.credential_id, id(0x0190_f3a0));
        assert!(matches(s, &t.hash));
        assert_eq!(hash(s), t.hash);
        let other = issue(CredentialKind::ApiToken, id(0x0190_f3a0));
        assert!(!matches(other.plaintext.expose_secret(), &t.hash));
        for kind in [CredentialKind::Session, CredentialKind::Enrollment] {
            let t = issue(kind, id(9));
            assert_eq!(parse(t.plaintext.expose_secret()).unwrap().kind, kind);
        }
    }

    #[test]
    fn issues_and_parses_cluster_tokens() {
        let t = issue(CredentialKind::ClusterToken, id(0xabc));
        let s = t.plaintext.expose_secret();
        assert!(s.starts_with("muc_"), "{s}");
        assert_eq!(s.len(), 80);
        let parsed = parse(s).unwrap();
        assert_eq!(parsed.kind, CredentialKind::ClusterToken);
        assert_eq!(parsed.credential_id, id(0xabc));
    }

    #[test]
    fn parse_rejects_malformed() {
        let good = issue(CredentialKind::Session, id(7));
        let s = good.plaintext.expose_secret().to_string();
        assert!(parse(&s).is_some());
        let cases = [
            format!("mux{}", &s[3..]),
            format!("{}A{}", &s[..4], &s[5..]),
            s[..79].to_string(),
            format!("{s}A"),
            format!("{}={}", &s[..40], &s[41..]),
            format!("{}x{}", &s[..3], &s[4..]),
            format!("{}x{}", &s[..36], &s[37..]),
            String::new(),
            "mut_".to_string(),
            format!("mut_{}_{}", "é".repeat(16), "a".repeat(43)),
            format!("mut_{}_{}", "a".repeat(32), "é".repeat(21)),
        ];
        for c in &cases {
            assert!(parse(c).is_none(), "{c}");
        }
    }

    #[test]
    fn bootstrap_credential_id_is_derived_from_the_secret() {
        let secret = &"0".repeat(64);
        // SHA-256 of "meshuptime-bootstrap-v1:" + secret, first 16 bytes, as a version 8 UUID
        // (computed independently). Every node and every release must derive this same id.
        assert_eq!(
            bootstrap_credential_id(secret),
            CredentialId::from_uuid(
                Uuid::parse_str("444f7e5e-2864-8758-8547-1a13cd98fb9b").unwrap()
            )
        );
        assert_eq!(
            bootstrap_credential_id(secret),
            bootstrap_credential_id(secret)
        );
        let id = bootstrap_credential_id(secret).as_uuid();
        assert_eq!(id.get_version_num(), 8);
        assert_eq!(id.get_variant(), uuid::Variant::RFC4122);
        assert_ne!(
            bootstrap_credential_id(secret),
            bootstrap_credential_id(&secret.replace('0', "1"))
        );
        // The id is not the stored hash: it is domain-separated from it.
        assert_ne!(id.simple().to_string(), hash(secret).as_str()[..32]);
    }

    #[test]
    fn token_prefixes_are_recognised_without_the_rest() {
        for kind in CredentialKind::ALL {
            let t = issue(kind, id(3));
            assert_eq!(token_prefix(t.plaintext.expose_secret()), Some(kind));
            assert_eq!(token_prefix(&format!("{}_", kind.prefix())), Some(kind));
            assert_eq!(
                token_prefix(&format!("{}_garbage", kind.prefix())),
                Some(kind)
            );
            assert_eq!(token_prefix(kind.prefix()), None);
            assert_eq!(token_prefix(&format!("{}x_", kind.prefix())), None);
        }
        for s in [
            "",
            "mu_",
            "mux_secret",
            "MUB_secret",
            " mub_secret",
            "00112233",
        ] {
            assert_eq!(token_prefix(s), None, "{s}");
        }
    }

    #[test]
    fn secrets_differ() {
        let a = issue(CredentialKind::ApiToken, id(1));
        let b = issue(CredentialKind::ApiToken, id(1));
        assert_ne!(a.plaintext.expose_secret(), b.plaintext.expose_secret());
        assert_ne!(a.hash, b.hash);
    }
}
