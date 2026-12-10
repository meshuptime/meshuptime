//! A software WebAuthn authenticator for tests: resident (discoverable) ES256 credentials,
//! `none` attestation, and the JSON a browser's `PublicKeyCredential.toJSON()` produces.
//! The relying party under test verifies everything it emits, so a mistake here fails
//! tests instead of hiding bugs. Knobs produce the bad inputs negative tests need.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const FLAG_UP: u8 = 0x01;
const FLAG_UV: u8 = 0x04;
const FLAG_AT: u8 = 0x40;

struct Credential {
    rp_id: String,
    id: Vec<u8>,
    key: SigningKey,
    user_handle: Vec<u8>,
}

/// A resident-key authenticator holding any number of credentials.
pub struct VirtualAuthenticator {
    credentials: Vec<Credential>,
    user_verified: bool,
    credential_id_len: usize,
    tamper_next: bool,
    ignore_exclude: bool,
    next_id: Option<Vec<u8>>,
}

impl Default for VirtualAuthenticator {
    fn default() -> Self {
        Self::new()
    }
}

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn unb64(v: &Value, what: &str) -> Result<Vec<u8>, String> {
    let s = v.as_str().ok_or_else(|| format!("{what} missing"))?;
    URL_SAFE_NO_PAD
        .decode(s.trim_end_matches('='))
        .map_err(|e| format!("{what}: {e}"))
}

fn random_key() -> SigningKey {
    loop {
        let mut bytes = [0u8; 32];
        rand::fill(&mut bytes);
        if let Ok(key) = SigningKey::from_slice(&bytes) {
            return key;
        }
    }
}

fn cbor_head(out: &mut Vec<u8>, major: u8, len: usize) {
    let m = major << 5;
    match len {
        0..=23 => out.push(m | len as u8),
        24..=255 => out.extend([m | 24, len as u8]),
        _ => out.extend([m | 25, (len >> 8) as u8, len as u8]),
    }
}

fn cbor_text(out: &mut Vec<u8>, s: &str) {
    cbor_head(out, 3, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn cbor_bytes(out: &mut Vec<u8>, b: &[u8]) {
    cbor_head(out, 2, b.len());
    out.extend_from_slice(b);
}

/// COSE_Key for an ES256 public key: `{1: 2, 3: -7, -1: 1, -2: x, -3: y}`.
fn cose_key(key: &SigningKey) -> Vec<u8> {
    let point = key.verifying_key().to_sec1_point(false);
    let bytes = point.as_bytes();
    let (x, y) = (&bytes[1..33], &bytes[33..65]);
    let mut out = vec![0xa5, 0x01, 0x02, 0x03, 0x26, 0x20, 0x01, 0x21];
    cbor_bytes(&mut out, x);
    out.push(0x22);
    cbor_bytes(&mut out, y);
    out
}

fn client_data(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
    json!({"type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false})
        .to_string()
        .into_bytes()
}

impl VirtualAuthenticator {
    pub fn new() -> Self {
        VirtualAuthenticator {
            credentials: Vec::new(),
            user_verified: true,
            credential_id_len: 32,
            tamper_next: false,
            ignore_exclude: false,
            next_id: None,
        }
    }

    /// The next registration attests this credential id (base64url) instead of a fresh one,
    /// as a buggy or hostile authenticator could.
    pub fn reuse_credential_id_once(&mut self, id_b64: &str) -> Result<(), String> {
        self.next_id = Some(unb64(&Value::from(id_b64), "credential id")?);
        Ok(())
    }

    /// When false, the UV flag is left unset (the RP must then refuse).
    pub fn set_user_verified(&mut self, verified: bool) {
        self.user_verified = verified;
    }

    /// Length in bytes of credential ids created from now on.
    pub fn set_credential_id_len(&mut self, len: usize) {
        self.credential_id_len = len;
    }

    /// Corrupts the next assertion signature.
    pub fn tamper_next_signature(&mut self) {
        self.tamper_next = true;
    }

    /// Registers even when `excludeCredentials` names a held credential (a hostile client).
    pub fn ignore_exclude_list(&mut self, ignore: bool) {
        self.ignore_exclude = ignore;
    }

    /// Ids of the held credentials, base64url, oldest first.
    pub fn credential_ids(&self) -> Vec<String> {
        self.credentials.iter().map(|c| b64(&c.id)).collect()
    }

    fn flags(&self, extra: u8) -> u8 {
        FLAG_UP | extra | if self.user_verified { FLAG_UV } else { 0 }
    }

    /// `navigator.credentials.create()` for the server's `{"publicKey": …}` options.
    pub fn register(&mut self, options: &Value, origin: &str) -> Result<Value, String> {
        let pk = &options["publicKey"];
        let rp_id = pk["rp"]["id"].as_str().ok_or("rp.id missing")?.to_string();
        let challenge = pk["challenge"].as_str().ok_or("challenge missing")?;
        let user_handle = unb64(&pk["user"]["id"], "user.id")?;
        if !self.ignore_exclude
            && let Some(excluded) = pk["excludeCredentials"].as_array()
        {
            for c in excluded {
                let id = unb64(&c["id"], "excludeCredentials.id")?;
                if self
                    .credentials
                    .iter()
                    .any(|held| held.rp_id == rp_id && held.id == id)
                {
                    return Err("InvalidStateError: credential already registered".into());
                }
            }
        }
        let key = random_key();
        let id = self.next_id.take().unwrap_or_else(|| {
            let mut id = vec![0u8; self.credential_id_len];
            rand::fill(id.as_mut_slice());
            id
        });
        let client_data = client_data("webauthn.create", challenge, origin);
        let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
        auth_data.push(self.flags(FLAG_AT));
        auth_data.extend_from_slice(&0u32.to_be_bytes());
        auth_data.extend_from_slice(&[0u8; 16]);
        auth_data.extend_from_slice(&(id.len() as u16).to_be_bytes());
        auth_data.extend_from_slice(&id);
        auth_data.extend_from_slice(&cose_key(&key));
        let mut attestation = vec![0xa3];
        cbor_text(&mut attestation, "fmt");
        cbor_text(&mut attestation, "none");
        cbor_text(&mut attestation, "attStmt");
        attestation.push(0xa0);
        cbor_text(&mut attestation, "authData");
        cbor_bytes(&mut attestation, &auth_data);
        let response = json!({
            "id": b64(&id),
            "rawId": b64(&id),
            "type": "public-key",
            "response": {
                "attestationObject": b64(&attestation),
                "clientDataJSON": b64(&client_data),
                "transports": ["internal"]
            },
            "clientExtensionResults": {"credProps": {"rk": true}}
        });
        self.credentials.push(Credential {
            rp_id,
            id,
            key,
            user_handle,
        });
        Ok(response)
    }

    /// `navigator.credentials.get()`: answers with the newest credential for the RP (or the
    /// newest one named in `allowCredentials`), including the user handle.
    pub fn authenticate(&mut self, options: &Value, origin: &str) -> Result<Value, String> {
        let pk = &options["publicKey"];
        let rp_id = pk["rpId"].as_str().ok_or("rpId missing")?;
        let challenge = pk["challenge"].as_str().ok_or("challenge missing")?;
        let allowed: Vec<Vec<u8>> = pk["allowCredentials"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| unb64(&c["id"], "id").ok())
                    .collect()
            })
            .unwrap_or_default();
        let flags = self.flags(0);
        let tamper = std::mem::take(&mut self.tamper_next);
        let cred = self
            .credentials
            .iter()
            .rev()
            .find(|c| c.rp_id == rp_id && (allowed.is_empty() || allowed.contains(&c.id)))
            .ok_or("NotAllowedError: no credential for this RP")?;
        let client_data = client_data("webauthn.get", challenge, origin);
        let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
        auth_data.push(flags);
        auth_data.extend_from_slice(&0u32.to_be_bytes());
        let mut signed = auth_data.clone();
        signed.extend_from_slice(&Sha256::digest(&client_data));
        let signature: Signature = cred.key.sign(&signed);
        let mut der = signature.to_der().as_bytes().to_vec();
        if tamper && let Some(last) = der.last_mut() {
            *last ^= 0x01;
        }
        Ok(json!({
            "id": b64(&cred.id),
            "rawId": b64(&cred.id),
            "type": "public-key",
            "response": {
                "authenticatorData": b64(&auth_data),
                "clientDataJSON": b64(&client_data),
                "signature": b64(&der),
                "userHandle": b64(&cred.user_handle)
            },
            "clientExtensionResults": {}
        }))
    }
}
