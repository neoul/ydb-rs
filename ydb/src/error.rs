use thiserror::Error;

/// Errors returned by ydb operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The YAML input could not be parsed or uses an unsupported construct.
    #[error("YAML error: {0}")]
    Yaml(String),
    /// A path or query expression is malformed, or cannot be used for this operation.
    #[error("invalid path: {0}")]
    InvalidPath(String),
    /// The addressed node does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Data does not fit its YANG annotation (type, list keys, key change).
    #[error("validation error: {0}")]
    Validation(String),
    /// A value could not be converted into the requested Rust type.
    #[error("deserialize error: {0}")]
    Deserialize(String),
    /// A Rust value could not be converted into a node.
    #[error("serialize error: {0}")]
    Serialize(String),
    /// The IPC address is malformed or uses an unknown scheme.
    #[error("invalid address: {0}")]
    InvalidAddress(String),
    /// The connection flags are malformed.
    #[error("invalid connect flags: {0}")]
    InvalidFlags(String),
    /// No IPC channel matches the request.
    #[error("not connected: {0}")]
    NotConnected(String),
    /// The address is already in use by this instance.
    #[error("already connected: {0}")]
    AlreadyConnected(String),
    /// A synchronous IPC request did not complete in time.
    #[error("timed out")]
    Timeout,
    /// A peer sent a malformed message.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// An operating-system I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Result type used throughout the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;
