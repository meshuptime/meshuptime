//! Request and response bodies. They mirror the domain types but are versioned with the API,
//! so storage formats can change without breaking clients.

pub mod account;
pub mod announcements;
pub mod audit;
pub mod auth;
pub mod channels;
pub mod events;
pub mod health;
pub mod incidents;
pub mod maintenance;
pub mod monitor;
pub mod node;
pub mod notifications;
pub mod setup;
pub mod status_pages;
pub mod system;
pub mod user;

/// RFC 3339 UTC rendering of a stored millisecond timestamp.
pub(crate) fn rfc3339(ts: meshuptime_domain::time::TimestampMs) -> String {
    ts.to_rfc3339()
}
