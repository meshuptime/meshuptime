//! The WebAuthn relying party (design § Passkeys), a thin wrapper over `webauthn-rs`.
//!
//! Requests and responses cross this boundary as JSON (`serde_json::Value`), exactly as the
//! browser produces and consumes them; typed parsing happens here. Every passkey is created
//! as a discoverable credential (`residentKey: required`) so sign-in never needs a username.
//! Stored counters are not written back (that would make passkey rows multi-writer); see
//! the design for what that costs.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use meshuptime_domain::auth::{MAX_CREDENTIAL_ID_B64_CHARS, MAX_PASSKEY_JSON_BYTES};
use meshuptime_domain::ids::UserId;
use serde_json::Value;
use url::Url;
use webauthn_rs::prelude::{
    DiscoverableAuthentication, Passkey, PasskeyRegistration, PublicKeyCredential,
    RegisterPublicKeyCredential,
};
use webauthn_rs::{Webauthn, WebauthnBuilder};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasskeySettings {
    /// The domain passkeys are bound to; every origin must be it or a subdomain of it.
    pub rp_id: String,
    pub rp_name: String,
    /// Where the frontend runs (where `navigator.credentials` is called), not the API.
    pub origins: Vec<Url>,
    pub allow_subdomains: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PasskeyError {
    #[error("passkey configuration: {0}")]
    Config(String),
    /// The client sent something that is not a WebAuthn response.
    #[error("malformed WebAuthn payload")]
    Malformed,
    /// A well-formed response that does not verify. The message is for logs only.
    #[error("passkey verification failed: {0}")]
    Verification(String),
    /// The credential is larger than this build stores.
    #[error("passkey too large to store")]
    TooLarge,
}

/// Server-side state of a registration ceremony.
#[derive(Debug)]
pub struct RegistrationState(PasskeyRegistration);

/// Server-side state of a sign-in ceremony.
#[derive(Debug)]
pub struct LoginState(DiscoverableAuthentication);

/// A verified new passkey, ready to store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisteredPasskey {
    /// The WebAuthn credential id, base64url without padding.
    pub credential_id: String,
    /// The serialized `webauthn-rs` passkey (public key material only).
    pub passkey_json: String,
}

pub struct PasskeyRp {
    webauthn: Webauthn,
    rp_id: String,
}

impl std::fmt::Debug for PasskeyRp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasskeyRp")
            .field("rp_id", &self.rp_id)
            .finish_non_exhaustive()
    }
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn verification(e: impl std::fmt::Display) -> PasskeyError {
    PasskeyError::Verification(e.to_string())
}

impl PasskeyRp {
    pub fn new(s: &PasskeySettings) -> Result<PasskeyRp, PasskeyError> {
        let config = |e: &dyn std::fmt::Display| PasskeyError::Config(e.to_string());
        let (first, rest) = s
            .origins
            .split_first()
            .ok_or_else(|| PasskeyError::Config("at least one origin is required".into()))?;
        let mut builder = WebauthnBuilder::new(&s.rp_id, first)
            .map_err(|e| config(&e))?
            .rp_name(&s.rp_name)
            .allow_subdomains(s.allow_subdomains);
        for origin in rest {
            builder = builder.append_allowed_origin(origin);
        }
        let webauthn = builder.build().map_err(|e| config(&e))?;
        Ok(PasskeyRp {
            webauthn,
            rp_id: s.rp_id.clone(),
        })
    }

    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    /// Options for `navigator.credentials.create()`. `exclude` lists the user's existing
    /// credential ids (base64url) so the same authenticator is not registered twice.
    pub fn start_registration(
        &self,
        user: UserId,
        username: &str,
        display_name: &str,
        exclude: &[String],
    ) -> Result<(Value, RegistrationState), PasskeyError> {
        let exclude = exclude
            .iter()
            .map(|id| URL_SAFE_NO_PAD.decode(id))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| PasskeyError::Malformed)?;
        let exclude = (!exclude.is_empty()).then_some(exclude);
        let (ccr, state) = self
            .webauthn
            .start_passkey_registration(user.as_uuid(), username, display_name, exclude)
            .map_err(verification)?;
        let mut options = serde_json::to_value(&ccr).map_err(verification)?;
        // Every passkey must be discoverable: sign-in is username-less.
        if let Some(selection) = options
            .get_mut("publicKey")
            .and_then(|pk| pk.get_mut("authenticatorSelection"))
            .and_then(Value::as_object_mut)
        {
            selection.insert("residentKey".into(), Value::from("required"));
            selection.insert("requireResidentKey".into(), Value::from(true));
        }
        Ok((options, RegistrationState(state)))
    }

    pub fn finish_registration(
        &self,
        response: &Value,
        state: &RegistrationState,
    ) -> Result<RegisteredPasskey, PasskeyError> {
        let response: RegisterPublicKeyCredential =
            serde_json::from_value(response.clone()).map_err(|_| PasskeyError::Malformed)?;
        let passkey = self
            .webauthn
            .finish_passkey_registration(&response, &state.0)
            .map_err(verification)?;
        let credential_id = b64(passkey.cred_id().as_ref());
        let passkey_json = serde_json::to_string(&passkey).map_err(verification)?;
        if credential_id.len() > MAX_CREDENTIAL_ID_B64_CHARS
            || passkey_json.len() > MAX_PASSKEY_JSON_BYTES
        {
            return Err(PasskeyError::TooLarge);
        }
        Ok(RegisteredPasskey {
            credential_id,
            passkey_json,
        })
    }

    /// Options for a username-less `navigator.credentials.get()` (conditional mediation).
    pub fn start_login(&self) -> Result<(Value, LoginState), PasskeyError> {
        let (rcr, state) = self
            .webauthn
            .start_discoverable_authentication()
            .map_err(verification)?;
        let options = serde_json::to_value(&rcr).map_err(verification)?;
        Ok((options, LoginState(state)))
    }

    /// The user handle and credential id an assertion claims (not yet verified).
    pub fn identify(&self, response: &Value) -> Result<(UserId, String), PasskeyError> {
        let response: PublicKeyCredential =
            serde_json::from_value(response.clone()).map_err(|_| PasskeyError::Malformed)?;
        let (user, credential_id) = self
            .webauthn
            .identify_discoverable_authentication(&response)
            .map_err(|_| PasskeyError::Malformed)?;
        Ok((UserId::from_uuid(user), b64(credential_id)))
    }

    /// Verifies the assertion against the stored passkey and the ceremony's challenge.
    pub fn finish_login(
        &self,
        response: &Value,
        state: LoginState,
        passkey_json: &str,
    ) -> Result<(), PasskeyError> {
        let response: PublicKeyCredential =
            serde_json::from_value(response.clone()).map_err(|_| PasskeyError::Malformed)?;
        let passkey: Passkey = serde_json::from_str(passkey_json)
            .map_err(|_| PasskeyError::Verification("stored passkey is unreadable".into()))?;
        self.webauthn
            .finish_discoverable_authentication_v2(&response, state.0, &passkey)
            .map(|_| ())
            .map_err(verification)
    }
}
