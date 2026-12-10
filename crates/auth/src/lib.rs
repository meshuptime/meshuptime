//! Authentication primitives:
//! credential token strings, CSRF tokens, a keyed rate limiter, the client address behind a
//! request and the in-memory WebAuthn ceremony store. No I/O and no storage.

pub mod ceremony;
pub mod client;
pub mod csrf;
pub mod passkey;
pub mod ratelimit;
pub mod token;
