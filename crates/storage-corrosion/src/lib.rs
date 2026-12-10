//! Corrosion-backed repositories (ADR-0009). The only crate that knows SQL.

pub mod map;
pub mod schema;
pub mod sql;
mod store;

pub use store::{CorrosionStore, map_error};
