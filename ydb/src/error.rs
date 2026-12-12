use thiserror::Error;

/// Errors returned by ydb operations.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The YAML input could not be parsed or uses an unsupported construct.
    #[error("YAML error: {0}")]
    Yaml(String),
    /// A YANG module is unusable: bad syntax, no `module` statement, or (unless
    /// the schema is lenient) a reference that cannot be resolved. `line` is 0
    /// when the problem is not at a specific line.
    #[error("YANG error: {}", schema_where(file, *line, msg))]
    Schema {
        /// The `.yang` file.
        file: String,
        /// 1-based line, or 0.
        line: usize,
        /// What is wrong.
        msg: String,
    },
    /// A YANG module (given by `import`, `include` or by name) is not on the search path.
    #[error("YANG module `{name}` not found (search path: {search})")]
    ModuleNotFound {
        /// The module name.
        name: String,
        /// The search path that was tried.
        search: String,
    },
    /// A path or query expression is malformed, or cannot be used for this operation.
    #[error("invalid path: {0}")]
    InvalidPath(String),
    /// The path is well formed but does not fit the data it addresses: a
    /// non-index key on a sequence, an index out of range, wrong list keys.
    #[error("path does not match the data: {0}")]
    PathMismatch(String),
    /// The addressed node does not exist.
    #[error("not found: {0}")]
    NotFound(String),
    /// Data does not fit its YANG annotation (type, list keys, key change).
    #[error("validation error: {0}")]
    Validation(String),
    /// Data that a YANG schema does not permit.
    #[error("validation error: {0}")]
    Constraint(Box<crate::schema::Issue>),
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
    /// The hub or another peer answered with an error (docs/ipc-design.md,
    /// "Error codes"): `code` is `no_owner`, `timeout`, `not_owner`, `busy`, ...
    #[error("{code}: {message}")]
    Remote {
        /// The error code.
        code: String,
        /// The explanation for people.
        message: String,
        /// Which constraint failed and where, if the hub says.
        detail: Option<Box<ErrorDetail>>,
    },
    /// A peer sent a malformed message.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// A lock request was refused because another lock covers part of the area
    /// (RFC 5717 §2.4.1.1 `lock-denied`; `owner` is its `session-id`).
    #[error("lock denied: {message} (held by session `{owner}`)")]
    LockDenied {
        /// The session that holds the conflicting lock.
        owner: String,
        /// What was refused.
        message: String,
    },
    /// A change was refused because another session's lock covers it (RFC 5717 §2.5
    /// `in-use`, app-tag `locked`).
    #[error("in use: {0}")]
    InUse(String),
    /// A `create` found that the data exists (RFC 6241 §7.2 `data-exists`).
    #[error("data exists: {0}")]
    DataExists(String),
    /// A `delete` or `none` found that the data does not exist (RFC 6241 §7.2
    /// `data-missing`).
    #[error("data missing: {0}")]
    DataMissing(String),
    /// Two updates of a `union_replace` set the same leaf to two values (gNMI
    /// `union_replace` §5.3.3.2, §5.3.4: `INVALID_ARGUMENT`).
    #[error("conflict: {0}")]
    Conflict(String),
    /// An `insert` names an entry that does not exist, or a bad key (RFC 7950 §15.7,
    /// §8.3.1 `bad-attribute`, app-tag `missing-instance`).
    #[error("bad attribute: {0}")]
    BadAttribute(String),
    /// An `insert` was used on a node that is not an `ordered-by user` list or leaf-list
    /// (RFC 7950 §8.3.1 `unknown-attribute`).
    #[error("unknown attribute: {0}")]
    UnknownAttribute(String),
    /// An argument has a value that is not allowed: a lock id that is not held by the
    /// session or is already taken (RFC 5717 §2.4.2 `invalid-value`).
    #[error("invalid value: {0}")]
    InvalidValue(String),
    /// An operating-system I/O error.
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// The fields of a refusal that the hub sends with its code (docs/error-detail-design.md).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorDetail {
    /// The `error-tag` (RFC 6241 Appendix A, RFC 7950 §15).
    pub error_tag: Option<String>,
    /// The `error-app-tag`.
    pub error_app_tag: Option<String>,
    /// The path of the node.
    pub error_path: Option<String>,
    /// The `error-info` elements: name and value.
    pub error_info: Vec<(String, String)>,
}

impl ErrorDetail {
    pub(crate) fn new(tag: &str, path: &str) -> ErrorDetail {
        ErrorDetail {
            error_tag: Some(tag.to_owned()),
            error_path: Some(path.to_owned()),
            ..ErrorDetail::default()
        }
    }
}

impl From<&crate::schema::Issue> for ErrorDetail {
    fn from(i: &crate::schema::Issue) -> ErrorDetail {
        ErrorDetail {
            error_tag: Some(i.error_tag.to_owned()),
            error_app_tag: i.error_app_tag.clone(),
            error_path: Some(i.path.to_slash()),
            error_info: i.error_info.clone(),
        }
    }
}

impl Error {
    /// The NETCONF `error-tag` (RFC 6241 Appendix A) for lock and edit errors, else `None`:
    /// `lock-denied`, `in-use`, `invalid-value`, `data-exists`, `data-missing`, `bad-attribute`,
    /// `unknown-attribute`.
    pub fn error_tag(&self) -> Option<&str> {
        match self {
            Error::Constraint(i) => Some(i.error_tag),
            Error::Remote { detail, .. } => detail.as_ref()?.error_tag.as_deref(),
            Error::LockDenied { .. } => Some("lock-denied"),
            Error::InUse(_) => Some("in-use"),
            Error::InvalidValue(_) => Some("invalid-value"),
            Error::DataExists(_) => Some("data-exists"),
            Error::DataMissing(_) => Some("data-missing"),
            Error::BadAttribute(_) => Some("bad-attribute"),
            Error::UnknownAttribute(_) => Some("unknown-attribute"),
            _ => None,
        }
    }

    /// The `error-app-tag` that goes with [`Error::error_tag`]: `locked` for `InUse`.
    pub fn error_app_tag(&self) -> Option<&str> {
        match self {
            Error::Constraint(i) => i.error_app_tag.as_deref(),
            Error::Remote { detail, .. } => detail.as_ref()?.error_app_tag.as_deref(),
            Error::InUse(_) => Some("locked"),
            Error::BadAttribute(_) => Some("missing-instance"),
            _ => None,
        }
    }

    /// The path of the node that a schema error is about.
    pub fn error_path(&self) -> Option<String> {
        match self {
            Error::Constraint(i) => Some(i.path.to_slash()),
            Error::Remote { detail, .. } => detail.as_ref()?.error_path.clone(),
            _ => None,
        }
    }

    /// The `error-info` elements of a schema error: name and value.
    pub fn error_info(&self) -> &[(String, String)] {
        match self {
            Error::Constraint(i) => &i.error_info,
            Error::Remote {
                detail: Some(d), ..
            } => &d.error_info,
            _ => &[],
        }
    }

    /// The `session-id` of the lock owner for `LockDenied` (RFC 5717 §2.4.1.1).
    pub fn lock_owner(&self) -> Option<&str> {
        match self {
            Error::LockDenied { owner, .. } => Some(owner),
            _ => None,
        }
    }
}

fn schema_where(file: &str, line: usize, msg: &str) -> String {
    if line == 0 {
        format!("{file}: {msg}")
    } else {
        format!("{file}:{line}: {msg}")
    }
}

/// Result type used throughout the crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;
