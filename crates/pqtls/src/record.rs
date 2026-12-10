//! Hooks that record what a client handshake negotiated. They wrap rustls's own verifier and
//! never change a decision: every verification result is the inner verifier's.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{
    ClientSessionStore, ResolvesClientCert, Tls12ClientSessionValue, Tls13ClientSessionValue,
};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::sign::{CertifiedKey, Signer, SigningKey};
use rustls::{DigitallySignedStruct, NamedGroup, SignatureScheme};

/// What one client handshake observed.
#[derive(Clone, Debug, Default)]
pub(crate) struct HandshakeLog {
    /// The group of the server's key share, as rustls reports it to the session store.
    pub kx_group: Option<NamedGroup>,
    pub server_certificate: Option<CertificateDer<'static>>,
    /// The scheme of the server's CertificateVerify signature.
    pub server_signature: Option<SignatureScheme>,
    /// TLS 1.3 session tickets the server issued.
    pub tickets: usize,
    pub verify_errors: Vec<String>,
}

pub(crate) type SharedLog = Arc<Mutex<HandshakeLog>>;

pub(crate) fn lock(log: &SharedLog) -> MutexGuard<'_, HandshakeLog> {
    log.lock().unwrap_or_else(PoisonError::into_inner)
}

/// rustls's WebPKI server verifier, recording the certificate and signature it was shown.
#[derive(Debug)]
pub(crate) struct RecordingServerVerifier {
    pub inner: Arc<WebPkiServerVerifier>,
    pub log: SharedLog,
}

impl ServerCertVerifier for RecordingServerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let result = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );
        let mut log = lock(&self.log);
        log.server_certificate = Some(end_entity.clone().into_owned());
        if let Err(e) = &result {
            log.verify_errors.push(format!("server certificate: {e}"));
        }
        result
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let result = self.inner.verify_tls12_signature(message, cert, dss);
        lock(&self.log)
            .verify_errors
            .push("server attempted a TLS 1.2 signature".into());
        result
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        let result = self.inner.verify_tls13_signature(message, cert, dss);
        let mut log = lock(&self.log);
        log.server_signature = Some(dss.scheme);
        if let Err(e) = &result {
            log.verify_errors.push(format!("server signature: {e}"));
        }
        result
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        self.inner.requires_raw_public_keys()
    }
}

/// A session store that records the negotiated group and any tickets, and never offers a
/// stored session back: each probe is a fresh, full handshake.
#[derive(Debug)]
pub(crate) struct RecordingSessionStore {
    pub log: SharedLog,
}

impl ClientSessionStore for RecordingSessionStore {
    fn set_kx_hint(&self, _server_name: ServerName<'static>, group: NamedGroup) {
        lock(&self.log).kx_group = Some(group);
    }

    fn kx_hint(&self, _server_name: &ServerName<'_>) -> Option<NamedGroup> {
        None
    }

    fn set_tls12_session(
        &self,
        _server_name: ServerName<'static>,
        _value: Tls12ClientSessionValue,
    ) {
        lock(&self.log)
            .verify_errors
            .push("server offered a TLS 1.2 session".into());
    }

    fn tls12_session(&self, _server_name: &ServerName<'_>) -> Option<Tls12ClientSessionValue> {
        None
    }

    fn remove_tls12_session(&self, _server_name: &ServerName<'static>) {}

    fn insert_tls13_ticket(
        &self,
        _server_name: ServerName<'static>,
        _value: Tls13ClientSessionValue,
    ) {
        lock(&self.log).tickets += 1;
    }

    fn take_tls13_ticket(
        &self,
        _server_name: &ServerName<'static>,
    ) -> Option<Tls13ClientSessionValue> {
        None
    }
}

/// A hostile client's certificate choice: always presents its certificate and signs with its
/// own key's scheme, whatever the server's CertificateRequest allows. A compliant client with a
/// classical key sends no certificate at all; this one makes the server's verifier decide.
#[derive(Debug)]
pub(crate) struct InsistingClientCert(pub Arc<CertifiedKey>);

impl ResolvesClientCert for InsistingClientCert {
    fn resolve(
        &self,
        _root_hint_subjects: &[&[u8]],
        _sigschemes: &[SignatureScheme],
    ) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// A signing key that ignores the offered schemes and uses its own.
#[derive(Debug)]
pub(crate) struct AnySchemeKey(pub Arc<dyn SigningKey>);

const EVERY_SCHEME: [SignatureScheme; 10] = [
    SignatureScheme::ML_DSA_65,
    SignatureScheme::ML_DSA_44,
    SignatureScheme::ML_DSA_87,
    SignatureScheme::ECDSA_NISTP256_SHA256,
    SignatureScheme::ECDSA_NISTP384_SHA384,
    SignatureScheme::ECDSA_NISTP521_SHA512,
    SignatureScheme::ED25519,
    SignatureScheme::RSA_PSS_SHA256,
    SignatureScheme::RSA_PSS_SHA384,
    SignatureScheme::RSA_PSS_SHA512,
];

impl SigningKey for AnySchemeKey {
    fn choose_scheme(&self, _offered: &[SignatureScheme]) -> Option<Box<dyn Signer>> {
        self.0.choose_scheme(&EVERY_SCHEME)
    }

    fn algorithm(&self) -> rustls::SignatureAlgorithm {
        self.0.algorithm()
    }
}
