/// Storage failures as the application sees them. Messages are for logs only and may contain
/// backend detail; they never reach API clients (the API maps these to fixed problem types).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StorageError {
    /// The store cannot be reached or is overloaded; nothing was written.
    #[error("storage unavailable: {0}")]
    Unavailable(String),
    /// A write may or may not have been applied.
    #[error("write outcome unknown: {0}")]
    AmbiguousWrite(String),
    /// The store's schema lacks tables or columns this build needs.
    #[error("storage schema incompatible: {0}")]
    SchemaIncompatible(String),
    /// The store refused a statement (a bug, or a constraint).
    #[error("storage rejected the request: {0}")]
    Rejected(String),
    #[error("internal storage error: {0}")]
    Internal(String),
}
