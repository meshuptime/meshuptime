//! Post-quantum transport for the Corrosion gossip mesh (Phase 0).
//!
//! - [`policy`]: the approved policy (TLS 1.3, X25519MLKEM768, ML-DSA-65, mutual authentication,
//!   no resumption) as rustls/quinn configurations and as checks on what was negotiated.
//! - [`pki`]: an ML-DSA-65 certificate authority for nodes, and classical material for tests.
//! - [`certinfo`]: a certificate's real key and signature algorithms, read from its DER.
//! - [`probe`]: connects to a gossip endpoint with a chosen offer and reports the outcome.
//! - [`gate`]: refuses a Corrosion configuration or endpoint that cannot satisfy the policy.
//! - [`wire`]: a UDP relay that reads the TLS handshake between two peers from QUIC Initial
//!   packets.

pub mod certinfo;
pub mod gate;
pub mod pki;
pub mod policy;
pub mod probe;
mod record;
pub mod wire;
