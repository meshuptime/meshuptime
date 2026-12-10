//! Status pages (design D1–D4, D10–D12): the JSON of a `status_page` config document, its
//! validation, the public component ids, who owns a contested slug or domain after a
//! partition, and the public summary a page serves, with its uptime bars.

mod announcement;
mod claims;
mod feed;
#[cfg(test)]
mod fixtures;
mod page;
mod summary;
mod uptime;

pub use announcement::*;
pub use claims::{ClaimField, Claims, Conflict};
pub use feed::*;
pub use page::*;
pub use summary::*;
pub use uptime::*;
