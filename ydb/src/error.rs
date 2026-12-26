use std::fmt;

/// Which part refused (docs/errors.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    /// The connection and the form of a message.
    Transport,
    /// The rules of an operation: who can do it, and when.
    Protocol,
    /// The content of the tree.
    Data,
    /// A YANG rule.
    Schema,
}

impl Layer {
    /// The name in text and on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Layer::Transport => "transport",
            Layer::Protocol => "protocol",
            Layer::Data => "data",
            Layer::Schema => "schema",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Layer> {
        [
            Layer::Transport,
            Layer::Protocol,
            Layer::Data,
            Layer::Schema,
        ]
        .into_iter()
        .find(|l| l.as_str() == s)
    }
}

impl fmt::Display for Layer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Errors returned by ydb operations.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The YAML input could not be parsed or uses an unsupported construct.
    Yaml(String),
    /// A YANG module is unusable: bad syntax, no `module` statement, or (unless
    /// the schema is lenient) a reference that cannot be resolved. `line` is 0
    /// when the problem is not at a specific line.
    Schema {
        /// The `.yang` file.
        file: String,
        /// 1-based line, or 0.
        line: usize,
        /// What is wrong.
        msg: String,
    },
    /// A YANG module (given by `import`, `include` or by name) is not on the search path.
    ModuleNotFound {
        /// The module name.
        name: String,
        /// The search path that was tried.
        search: String,
    },
    /// A path or query expression is malformed, or cannot be used for this operation.
    InvalidPath(String),
    /// The path is well formed but does not fit the data it addresses: a
    /// non-index key on a sequence, an index out of range, wrong list keys.
    PathMismatch(String),
    /// The addressed node does not exist.
    NotFound(String),
    /// Data does not fit its YANG annotation (type, list keys, key change).
    Validation(String),
    /// Data that a YANG schema does not permit.
    Constraint(Box<crate::schema::Issue>),
    /// A value could not be converted into the requested Rust type.
    Deserialize(String),
    /// A Rust value could not be converted into a node.
    Serialize(String),
    /// The IPC address is malformed or uses an unknown scheme.
    InvalidAddress(String),
    /// The connection flags are malformed.
    InvalidFlags(String),
    /// No IPC channel matches the request.
    NotConnected(String),
    /// The address is already in use by this instance.
    AlreadyConnected(String),
    /// The send queue of the peer is full. The connection is there: try again after the
    /// peer serves the connection (`PeerOptions::send_queue`).
    QueueFull(String),
    /// A synchronous IPC request did not complete in time.
    Timeout,
    /// The hub or another peer answered with an error (docs/errors.md): `code` is
    /// `no_owner`, `timeout`, `not_owner`, `busy`, ...
    Remote {
        /// The error code.
        code: String,
        /// The explanation for people.
        message: String,
        /// Which constraint failed and where, if the hub says.
        detail: Option<Box<ErrorDetail>>,
    },
    /// A peer sent a malformed message.
    Protocol(String),
    /// A lock request was refused because another lock covers part of the area
    /// (RFC 5717 §2.4.1.1 `lock-denied`; `owner` is its `session-id`).
    LockDenied {
        /// The session that holds the conflicting lock.
        owner: String,
        /// What was refused.
        message: String,
    },
    /// A change was refused because another session's lock covers it (RFC 5717 §2.5
    /// `in-use`, app-tag `locked`).
    InUse(String),
    /// A `create` found that the data exists (RFC 6241 §7.2 `data-exists`).
    DataExists(String),
    /// A `delete` or `none` found that the data does not exist (RFC 6241 §7.2
    /// `data-missing`).
    DataMissing(String),
    /// Two updates of a `union_replace` set the same leaf to two values (gNMI
    /// `union_replace` §5.3.3.2, §5.3.4: `INVALID_ARGUMENT`).
    Conflict(String),
    /// An `insert` names an entry that does not exist, or a bad key (RFC 7950 §15.7,
    /// §8.3.1 `bad-attribute`, app-tag `missing-instance`).
    BadAttribute(String),
    /// An `insert` was used on a node that is not an `ordered-by user` list or leaf-list
    /// (RFC 7950 §8.3.1 `unknown-attribute`).
    UnknownAttribute(String),
    /// An argument has a value that is not allowed: a lock id that is not held by the
    /// session or is already taken (RFC 5717 §2.4.2 `invalid-value`).
    InvalidValue(String),
    /// An operating-system I/O error.
    Io(std::io::Error),
}

/// The fields of a refusal that the hub sends with its code (docs/errors.md).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorDetail {
    /// Which part refused.
    pub layer: Option<Layer>,
    /// The `error-tag` (RFC 6241 Appendix A, RFC 7950 §15).
    pub error_tag: Option<String>,
    /// The `error-app-tag`.
    pub error_app_tag: Option<String>,
    /// The path of the node.
    pub error_path: Option<String>,
    /// The `error-info` elements: name and value.
    pub error_info: Vec<(String, String)>,
}

/// One error or one warning in a notice of the hub: an entry of `errors` or of `warnings`
/// (docs/errors.md).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ErrorEntry {
    /// The error code.
    pub code: String,
    /// The explanation for people.
    pub message: String,
    /// Which constraint failed and where, if the hub says.
    pub detail: ErrorDetail,
}

impl std::fmt::Display for ErrorEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: ", self.code)?;
        if let Some(path) = &self.detail.error_path {
            write!(f, "{path}: ")?;
        }
        write!(f, "{}", self.message)
    }
}

impl ErrorDetail {
    pub(crate) fn new(tag: &str, path: &str) -> ErrorDetail {
        ErrorDetail {
            layer: Some(Layer::Data),
            error_tag: Some(tag.to_owned()),
            error_path: Some(path.to_owned()),
            ..ErrorDetail::default()
        }
    }
}

impl From<&crate::schema::Issue> for ErrorDetail {
    fn from(i: &crate::schema::Issue) -> ErrorDetail {
        ErrorDetail {
            layer: Some(Layer::Schema),
            error_tag: Some(i.error_tag.to_owned()),
            error_app_tag: i.error_app_tag.clone(),
            error_path: Some(i.path.to_slash()),
            error_info: i.error_info.clone(),
        }
    }
}

impl From<&Error> for ErrorDetail {
    fn from(e: &Error) -> ErrorDetail {
        ErrorDetail {
            layer: Some(e.layer()),
            error_tag: Some(e.error_tag().to_owned()),
            error_app_tag: e.error_app_tag().map(str::to_owned),
            error_path: e.error_path(),
            error_info: e.error_info().to_vec(),
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => e.source(),
            _ => None,
        }
    }
}

/// The text form `<layer> <error-tag> (<code>): <path>: <message>`.
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {} ({}): ",
            self.layer(),
            self.error_tag(),
            self.code()
        )?;
        if let Some(p) = self.error_path() {
            write!(f, "{p}: ")?;
        }
        f.write_str(&self.message())
    }
}

impl Error {
    /// Which part refused.
    pub fn layer(&self) -> Layer {
        match self {
            Error::Yaml(_)
            | Error::InvalidAddress(_)
            | Error::InvalidFlags(_)
            | Error::NotConnected(_)
            | Error::AlreadyConnected(_)
            | Error::QueueFull(_)
            | Error::Protocol(_)
            | Error::Io(_) => Layer::Transport,
            Error::Timeout
            | Error::LockDenied { .. }
            | Error::InUse(_)
            | Error::InvalidValue(_) => Layer::Protocol,
            Error::InvalidPath(_)
            | Error::PathMismatch(_)
            | Error::NotFound(_)
            | Error::Deserialize(_)
            | Error::Serialize(_)
            | Error::DataExists(_)
            | Error::DataMissing(_)
            | Error::Conflict(_)
            | Error::BadAttribute(_)
            | Error::UnknownAttribute(_) => Layer::Data,
            Error::Schema { .. }
            | Error::ModuleNotFound { .. }
            | Error::Validation(_)
            | Error::Constraint(_) => Layer::Schema,
            Error::Remote { code, detail, .. } => detail
                .as_ref()
                .and_then(|d| d.layer)
                .unwrap_or_else(|| of_code(code).0),
        }
    }

    /// The class of the error, for a program. The hub and the library use the same codes
    /// (docs/errors.md).
    pub fn code(&self) -> &str {
        match self {
            Error::Yaml(_) | Error::Protocol(_) => "bad_request",
            Error::NotConnected(_) => "connection_lost",
            Error::Io(_) => "io_error",
            Error::QueueFull(_) => "queue_full",
            Error::InvalidAddress(_) | Error::InvalidFlags(_) | Error::AlreadyConnected(_) => {
                "bad_address"
            }
            Error::Timeout => "timeout",
            Error::LockDenied { .. } => "lock_denied",
            Error::InUse(_) => "in_use",
            Error::DataExists(_) => "exists",
            Error::NotFound(_) | Error::DataMissing(_) => "missing",
            Error::InvalidPath(_) | Error::PathMismatch(_) => "bad_path",
            Error::InvalidValue(_) => "bad_value",
            Error::Deserialize(_)
            | Error::Serialize(_)
            | Error::Conflict(_)
            | Error::BadAttribute(_)
            | Error::UnknownAttribute(_)
            | Error::Validation(_)
            | Error::Constraint(_) => "invalid",
            Error::Schema { .. } | Error::ModuleNotFound { .. } => "bad_module",
            Error::Remote { code, .. } => code,
        }
    }

    /// The `error-tag` (RFC 6241 Appendix A).
    pub fn error_tag(&self) -> &str {
        match self {
            Error::Yaml(_) | Error::Protocol(_) => "malformed-message",
            // RFC 6241 Appendix A: insufficient resources
            Error::QueueFull(_) => "resource-denied",
            Error::InvalidAddress(_)
            | Error::InvalidFlags(_)
            | Error::NotConnected(_)
            | Error::AlreadyConnected(_)
            | Error::Io(_)
            | Error::Timeout
            | Error::Schema { .. }
            | Error::ModuleNotFound { .. } => "operation-failed",
            Error::InvalidPath(_)
            | Error::PathMismatch(_)
            | Error::Deserialize(_)
            | Error::Serialize(_)
            | Error::Validation(_)
            | Error::Conflict(_)
            | Error::InvalidValue(_) => "invalid-value",
            Error::NotFound(_) | Error::DataMissing(_) => "data-missing",
            Error::DataExists(_) => "data-exists",
            Error::Constraint(i) => i.error_tag,
            Error::LockDenied { .. } => "lock-denied",
            Error::InUse(_) => "in-use",
            Error::BadAttribute(_) => "bad-attribute",
            Error::UnknownAttribute(_) => "unknown-attribute",
            Error::Remote { code, detail, .. } => detail
                .as_ref()
                .and_then(|d| d.error_tag.as_deref())
                .unwrap_or_else(|| of_code(code).1),
        }
    }

    /// The reason for people, without the path and without the layer and tag.
    pub fn message(&self) -> String {
        match self {
            Error::Yaml(m) => m.clone(),
            Error::Schema { file, line, msg } => schema_where(file, *line, msg),
            Error::ModuleNotFound { name, search } => {
                format!("YANG module `{name}` not found (search path: {search})")
            }
            Error::NotFound(m) => format!("not found: {m}"),
            Error::Constraint(i) => i.message.clone(),
            Error::InvalidAddress(m) => format!("invalid address: {m}"),
            Error::InvalidFlags(m) => format!("invalid connect flags: {m}"),
            Error::NotConnected(m) => format!("not connected: {m}"),
            Error::AlreadyConnected(m) => format!("already connected: {m}"),
            Error::QueueFull(m) => m.clone(),
            Error::Timeout => "timed out".into(),
            Error::LockDenied { owner, message } => {
                format!("{message} (held by session `{owner}`)")
            }
            Error::DataExists(_) => "data exists".into(),
            Error::DataMissing(_) => "data is missing".into(),
            Error::Io(e) => e.to_string(),
            Error::Remote { message, .. }
            | Error::InvalidPath(message)
            | Error::PathMismatch(message)
            | Error::Validation(message)
            | Error::Deserialize(message)
            | Error::Serialize(message)
            | Error::Protocol(message)
            | Error::InUse(message)
            | Error::Conflict(message)
            | Error::BadAttribute(message)
            | Error::UnknownAttribute(message)
            | Error::InvalidValue(message) => message.clone(),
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

    /// The node that the error is about. The library gives the `.` form, and an error of
    /// the hub gives the `/` form.
    pub fn error_path(&self) -> Option<String> {
        match self {
            Error::Constraint(i) => Some(i.path.to_string()),
            Error::DataExists(p) | Error::DataMissing(p) => Some(p.clone()),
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

/// The layer and tag of a code of the hub, for a reply that does not give them.
pub(crate) fn of_code(code: &str) -> (Layer, &'static str) {
    match code {
        "bad_request" | "unknown_type" | "bad_hello" => (Layer::Transport, "malformed-message"),
        "unknown_op" | "unsupported_version" | "no_common_codec" => {
            (Layer::Transport, "operation-not-supported")
        }
        "connection_lost" => (Layer::Transport, "operation-failed"),
        "queue_full" => (Layer::Transport, "resource-denied"),
        // RFC 6241 Appendix A: the requested operation is not supported
        "no_handler" => (Layer::Protocol, "operation-not-supported"),
        "bad_value" => (Layer::Protocol, "invalid-value"),
        "exists" => (Layer::Data, "data-exists"),
        "missing" => (Layer::Data, "data-missing"),
        "not_owner" | "denied" | "unauthorized" => (Layer::Protocol, "access-denied"),
        "busy" => (Layer::Protocol, "resource-denied"),
        "lock_denied" => (Layer::Protocol, "lock-denied"),
        "in_use" => (Layer::Protocol, "in-use"),
        "invalid" => (Layer::Data, "invalid-value"),
        _ => (Layer::Protocol, "operation-failed"),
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
