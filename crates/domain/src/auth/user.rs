//! Users: login names, profiles and lifecycle status.

use super::AuthDomainError;
use serde::{Deserialize, Serialize};
use std::fmt;

/// An immutable, lowercase login name (it may be an email address). Sign-in never uses it:
/// passkeys identify the user, so uniqueness is best-effort (see the design).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Username(String);

impl Username {
    pub const MIN_CHARS: usize = 3;
    pub const MAX_CHARS: usize = 64;

    /// Lowercases ASCII, then requires 3–64 characters from `[a-z0-9._@+-]`.
    pub fn parse(s: &str) -> Result<Username, AuthDomainError> {
        let lower = s.to_ascii_lowercase();
        if !lower
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'@' | b'+' | b'-'))
        {
            return Err(AuthDomainError::InvalidUsername(
                "may contain only a-z, 0-9 and . _ @ + -",
            ));
        }
        if !(Self::MIN_CHARS..=Self::MAX_CHARS).contains(&lower.len()) {
            return Err(AuthDomainError::InvalidUsername("must be 3-64 characters"));
        }
        Ok(Username(lower))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Username {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for Username {
    type Error = AuthDomainError;

    fn try_from(s: String) -> Result<Self, AuthDomainError> {
        Username::parse(&s)
    }
}

impl From<Username> for String {
    fn from(u: Username) -> String {
        u.0
    }
}

/// Optional personal details. Erased when the user is deleted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub display_name: Option<String>,
    pub email: Option<String>,
}

impl Profile {
    pub const MAX_DISPLAY_NAME_CHARS: usize = 128;
    pub const MAX_EMAIL_CHARS: usize = 254;

    pub fn validate(&self) -> Result<(), AuthDomainError> {
        let invalid = |m| Err(AuthDomainError::InvalidProfile(m));
        if let Some(name) = &self.display_name {
            if name.trim().is_empty() {
                return invalid("display_name must not be blank");
            }
            if name.trim() != name {
                return invalid("display_name must not start or end with whitespace");
            }
            if name.chars().count() > Self::MAX_DISPLAY_NAME_CHARS {
                return invalid("display_name must be at most 128 characters");
            }
            if name.chars().any(char::is_control) {
                return invalid("display_name must not contain control characters");
            }
        }
        if let Some(email) = &self.email {
            if email.chars().count() > Self::MAX_EMAIL_CHARS {
                return invalid("email must be at most 254 characters");
            }
            if !email_shape_ok(email) {
                return invalid("email must look like name@example.com");
            }
        }
        Ok(())
    }

    /// The stored form: both keys, in this order, `null` when absent.
    pub fn canonical_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

fn email_shape_ok(email: &str) -> bool {
    if email.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let mut parts = email.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !domain.contains("..")
}

/// `deleted` is terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UserStatus {
    Active,
    Disabled,
    Deleted,
}

impl UserStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            UserStatus::Active => "active",
            UserStatus::Disabled => "disabled",
            UserStatus::Deleted => "deleted",
        }
    }

    pub fn parse(s: &str) -> Result<UserStatus, AuthDomainError> {
        [
            UserStatus::Active,
            UserStatus::Disabled,
            UserStatus::Deleted,
        ]
        .into_iter()
        .find(|v| v.as_str() == s)
        .ok_or_else(|| AuthDomainError::InvalidStatus(s.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_normalizes_and_validates() {
        assert_eq!(
            Username::parse("Alice.Smith@Example.com").unwrap().as_str(),
            "alice.smith@example.com"
        );
        assert!(Username::parse("bob_1+ops-x").is_ok());
        for bad in ["ab", &"a".repeat(65), "al ice", "ålice", ""] {
            assert!(Username::parse(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            serde_json::from_str::<Username>("\"Carol\"")
                .unwrap()
                .as_str(),
            "carol"
        );
    }

    #[test]
    fn profile_validation() {
        let name = |n: &str| Profile {
            display_name: Some(n.to_string()),
            email: None,
        };
        let mail = |e: &str| Profile {
            display_name: None,
            email: Some(e.to_string()),
        };
        for bad in ["", "  ", &"x".repeat(129), "Alice\n", " Alice"] {
            assert!(name(bad).validate().is_err(), "{bad:?}");
        }
        assert!(name("Alice Smith").validate().is_ok());
        assert!(mail("a@b.co").validate().is_ok());
        let long = format!("{}@example.com", "a".repeat(243));
        assert_eq!(long.len(), 255);
        for bad in ["a@b", "a b@c.de", "@c.de", "a@@c.de", "a@.de", &long] {
            assert!(mail(bad).validate().is_err(), "{bad:?}");
        }
        assert!(Profile::default().validate().is_ok());
        assert_eq!(
            name("Alice").canonical_json(),
            r#"{"display_name":"Alice","email":null}"#
        );
    }

    #[test]
    fn status_round_trip() {
        for s in [
            UserStatus::Active,
            UserStatus::Disabled,
            UserStatus::Deleted,
        ] {
            assert_eq!(UserStatus::parse(s.as_str()).unwrap(), s);
        }
        assert!(UserStatus::parse("banned").is_err());
    }
}
