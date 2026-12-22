//! Session messages: `hello`, `welcome`, `error` and `ping`, and the choice
//! the hub makes between them (docs/ipc-design.md, "Session handshake").
//!
//! The messages are plain structs. [`Session::to_text`] and
//! [`Session::from_text`] write and read them as wire YAML ([`super::wire`]);
//! every scalar is text and each field says how to read it, so `lease_ms: 10000`
//! is a number here and nowhere else.

use super::wire::{self, Limits, Rejected, Value};

/// Largest frame accepted before the handshake is done.
pub(crate) const HANDSHAKE_MAX_FRAME: usize = 64 * 1024;
/// Smallest `max_frame` a peer may announce.
const MIN_MAX_FRAME: usize = 1024;
/// `max_frame` of a hub and of a peer that do not set one.
pub(crate) const STANDARD_MAX_FRAME: usize = 16 * 1024 * 1024;
/// Largest `max_frame` that a hub or a peer can set.
const LARGEST_MAX_FRAME: usize = 32 * 1024 * 1024;

/// Check a `max_frame` that a program sets.
pub(crate) fn check_max_frame(max_frame: usize) -> crate::Result<()> {
    if (MIN_MAX_FRAME..=LARGEST_MAX_FRAME).contains(&max_frame) {
        return Ok(());
    }
    Err(crate::Error::InvalidValue(format!(
        "max_frame must be {MIN_MAX_FRAME}..{LARGEST_MAX_FRAME}"
    )))
}
/// Longest peer name.
pub(crate) const MAX_NAME: usize = 128;

/// An inclusive range of protocol versions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Range {
    pub min: u32,
    pub max: u32,
}

/// What a peer does on the hub (a peer may do both).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Role {
    Provider,
    Consumer,
}

impl Role {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Role::Provider => "provider",
            Role::Consumer => "consumer",
        }
    }

    fn parse(s: &str) -> Option<Role> {
        match s {
            "provider" => Some(Role::Provider),
            "consumer" => Some(Role::Consumer),
            _ => None,
        }
    }
}

/// Error codes of the session messages (`unknown_type` and `bad_request` are
/// also used after the handshake).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ErrorCode {
    UnsupportedVersion,
    NoCommonCodec,
    BadHello,
    Unauthorized,
    UnknownType,
    BadRequest,
}

impl ErrorCode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ErrorCode::UnsupportedVersion => "unsupported_version",
            ErrorCode::NoCommonCodec => "no_common_codec",
            ErrorCode::BadHello => "bad_hello",
            ErrorCode::Unauthorized => "unauthorized",
            ErrorCode::UnknownType => "unknown_type",
            ErrorCode::BadRequest => "bad_request",
        }
    }

    fn parse(s: &str) -> Option<ErrorCode> {
        [
            ErrorCode::UnsupportedVersion,
            ErrorCode::NoCommonCodec,
            ErrorCode::BadHello,
            ErrorCode::Unauthorized,
            ErrorCode::UnknownType,
            ErrorCode::BadRequest,
        ]
        .into_iter()
        .find(|c| c.as_str() == s)
    }
}

/// First message of a peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Hello {
    pub proto: Range,
    pub name: String,
    pub roles: Vec<Role>,
    /// In order of preference.
    pub codecs: Vec<String>,
    /// A message at least this often; the hub's default when absent.
    pub lease_ms: Option<u64>,
    pub max_frame: usize,
    pub features: Vec<String>,
}

/// One datastore the hub owns. `write_permission` is `owner` or `any`.
/// `schema` names the YANG schema the datastore uses (none: schemaless).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Datastore {
    pub name: String,
    pub write_permission: String,
    pub schema: Option<String>,
    /// `all`, or `config`: no `config false` node (docs/datastore-pair-design.md).
    pub content: String,
    /// The datastore whose configuration this one shows in use.
    pub config_from: Option<String>,
    /// `keep` or `add`: does the hub add default values to `call` and `event` messages?
    pub message_defaults: String,
    /// The datastore that a `commit` of this candidate changes.
    pub commit_to: Option<String>,
}

/// The hub's answer to an acceptable `hello`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Welcome {
    pub proto: u32,
    pub codec: String,
    pub peer_id: String,
    pub lease_ms: u64,
    pub heartbeat_ms: u64,
    pub max_frame: usize,
    pub features: Vec<String>,
    pub hub_id: String,
    pub hub_state: String,
    pub datastores: Vec<Datastore>,
}

/// An error, after which the hub closes the connection when it answers a
/// `hello`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub code: ErrorCode,
    pub message: String,
    /// Versions the hub supports (for `unsupported_version`).
    pub supported: Option<Range>,
}

impl Failure {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Failure {
        Failure {
            code,
            message: message.into(),
            supported: None,
        }
    }
}

/// A session message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Session {
    Hello(Hello),
    Welcome(Welcome),
    Error(Failure),
    Ping { mid: Option<u64> },
}

/// A text that is not a valid session message, with the code the hub answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Invalid {
    pub code: ErrorCode,
    pub message: String,
}

impl Invalid {
    fn new(code: ErrorCode, message: impl Into<String>) -> Invalid {
        Invalid {
            code,
            message: message.into(),
        }
    }

    /// The `error` message that answers it.
    pub(crate) fn into_failure(self) -> Failure {
        Failure::new(self.code, self.message)
    }
}

fn field<'a>(v: &'a Value, name: &str) -> Result<&'a Value, String> {
    v.get(name).ok_or_else(|| format!("`{name}` is missing"))
}

fn text<'a>(v: &'a Value, name: &str) -> Result<&'a str, String> {
    field(v, name)?
        .as_str()
        .ok_or_else(|| format!("`{name}` must be a string"))
}

fn number(v: &Value, name: &str) -> Result<u64, String> {
    let t = text(v, name)?;
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("`{name}` must be a number"));
    }
    t.parse().map_err(|_| format!("`{name}` is too large"))
}

fn optional_number(v: &Value, name: &str) -> Result<Option<u64>, String> {
    if v.get(name).is_none() {
        return Ok(None);
    }
    number(v, name).map(Some)
}

fn strings(v: &Value, name: &str) -> Result<Vec<String>, String> {
    let Some(list) = v.get(name) else {
        return Ok(Vec::new());
    };
    let list = list
        .as_list()
        .ok_or_else(|| format!("`{name}` must be a list"))?;
    list.iter()
        .map(|i| {
            i.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("`{name}` must be a list of strings"))
        })
        .collect()
}

fn range(v: &Value, name: &str) -> Result<Range, String> {
    let r = field(v, name)?;
    let min = number(r, "min").map_err(|e| format!("`{name}`: {e}"))?;
    let max = number(r, "max").map_err(|e| format!("`{name}`: {e}"))?;
    let (min, max) = (
        u32::try_from(min).map_err(|_| format!("`{name}.min` is too large"))?,
        u32::try_from(max).map_err(|_| format!("`{name}.max` is too large"))?,
    );
    if min > max {
        return Err(format!("`{name}`: min is above max"));
    }
    Ok(Range { min, max })
}

fn range_value(r: Range) -> Value {
    Value::Map(vec![
        ("min".into(), Value::scalar(r.min)),
        ("max".into(), Value::scalar(r.max)),
    ])
}

fn list_value(items: &[String]) -> Value {
    Value::List(items.iter().map(Value::scalar).collect())
}

/// A peer name: not empty, not long, no control characters.
pub(crate) fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("`name` is empty".into());
    }
    if name.chars().count() > MAX_NAME {
        return Err(format!("`name` is longer than {MAX_NAME} characters"));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err("`name` has a control character".into());
    }
    Ok(())
}

fn hello_from(v: &Value) -> Result<Hello, String> {
    let name = text(v, "name")?.to_owned();
    valid_name(&name)?;
    let roles = strings(v, "roles")?
        .iter()
        .map(|r| Role::parse(r).ok_or_else(|| format!("unknown role `{r}`")))
        .collect::<Result<Vec<_>, _>>()?;
    if roles.is_empty() {
        return Err("`roles` is empty".into());
    }
    let codecs = strings(v, "codecs")?;
    if codecs.is_empty() {
        return Err("`codecs` is empty".into());
    }
    let max_frame = number(v, "max_frame")?;
    let max_frame = usize::try_from(max_frame).map_err(|_| "`max_frame` is too large")?;
    if max_frame < MIN_MAX_FRAME {
        return Err(format!("`max_frame` is below {MIN_MAX_FRAME}"));
    }
    Ok(Hello {
        proto: range(v, "proto")?,
        name,
        roles,
        codecs,
        lease_ms: optional_number(v, "lease_ms")?,
        max_frame,
        features: strings(v, "features")?,
    })
}

fn welcome_from(v: &Value) -> Result<Welcome, String> {
    let hub = field(v, "hub")?;
    let datastores = match v.get("datastores") {
        None => Vec::new(),
        Some(l) => l
            .as_list()
            .ok_or("`datastores` must be a list")?
            .iter()
            .map(|i| {
                Ok(Datastore {
                    name: text(i, "name")?.to_owned(),
                    write_permission: text(i, "write_permission")?.to_owned(),
                    schema: match i.get("schema") {
                        None => None,
                        Some(_) => Some(text(i, "schema")?.to_owned()),
                    },
                    content: match i.get("content") {
                        None => "all".to_owned(),
                        Some(_) => text(i, "content")?.to_owned(),
                    },
                    commit_to: match i.get("commit_to") {
                        None => None,
                        Some(_) => Some(text(i, "commit_to")?.to_owned()),
                    },
                    message_defaults: match i.get("message_defaults") {
                        None => "keep".to_owned(),
                        Some(_) => text(i, "message_defaults")?.to_owned(),
                    },
                    config_from: match i.get("config_from") {
                        None => None,
                        Some(_) => Some(text(i, "config_from")?.to_owned()),
                    },
                })
            })
            .collect::<Result<Vec<_>, String>>()?,
    };
    Ok(Welcome {
        proto: u32::try_from(number(v, "proto")?).map_err(|_| "`proto` is too large")?,
        codec: text(v, "codec")?.to_owned(),
        peer_id: text(v, "peer_id")?.to_owned(),
        lease_ms: number(v, "lease_ms")?,
        heartbeat_ms: number(v, "heartbeat_ms")?,
        max_frame: usize::try_from(number(v, "max_frame")?)
            .map_err(|_| "`max_frame` is too large")?,
        features: strings(v, "features")?,
        hub_id: text(hub, "id")?.to_owned(),
        hub_state: text(hub, "state")?.to_owned(),
        datastores,
    })
}

fn error_from(v: &Value) -> Result<Failure, String> {
    let code = text(v, "code")?;
    Ok(Failure {
        code: ErrorCode::parse(code).ok_or_else(|| format!("unknown error code `{code}`"))?,
        message: v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned(),
        supported: if v.get("supported").is_some() {
            Some(range(v, "supported")?)
        } else {
            None
        },
    })
}

impl Session {
    /// The message as a wire YAML value.
    pub(crate) fn to_value(&self) -> Value {
        let t = |s: &str| ("type".to_string(), Value::scalar(s));
        match self {
            Session::Hello(h) => {
                let mut m = vec![
                    t("hello"),
                    ("proto".into(), range_value(h.proto)),
                    ("name".into(), Value::scalar(&h.name)),
                    (
                        "roles".into(),
                        Value::List(h.roles.iter().map(|r| Value::scalar(r.as_str())).collect()),
                    ),
                    ("codecs".into(), list_value(&h.codecs)),
                ];
                if let Some(l) = h.lease_ms {
                    m.push(("lease_ms".into(), Value::scalar(l)));
                }
                m.push(("max_frame".into(), Value::scalar(h.max_frame)));
                m.push(("features".into(), list_value(&h.features)));
                Value::Map(m)
            }
            Session::Welcome(w) => Value::Map(vec![
                t("welcome"),
                ("proto".into(), Value::scalar(w.proto)),
                ("codec".into(), Value::scalar(&w.codec)),
                ("peer_id".into(), Value::scalar(&w.peer_id)),
                ("lease_ms".into(), Value::scalar(w.lease_ms)),
                ("heartbeat_ms".into(), Value::scalar(w.heartbeat_ms)),
                ("max_frame".into(), Value::scalar(w.max_frame)),
                ("features".into(), list_value(&w.features)),
                (
                    "hub".into(),
                    Value::Map(vec![
                        ("id".into(), Value::scalar(&w.hub_id)),
                        ("state".into(), Value::scalar(&w.hub_state)),
                    ]),
                ),
                (
                    "datastores".into(),
                    Value::List(
                        w.datastores
                            .iter()
                            .map(|i| {
                                let mut m = vec![
                                    ("name".into(), Value::scalar(&i.name)),
                                    (
                                        "write_permission".into(),
                                        Value::scalar(&i.write_permission),
                                    ),
                                ];
                                if let Some(s) = &i.schema {
                                    m.push(("schema".into(), Value::scalar(s)));
                                }
                                m.push(("content".into(), Value::scalar(&i.content)));
                                m.push((
                                    "message_defaults".into(),
                                    Value::scalar(&i.message_defaults),
                                ));
                                if let Some(c) = &i.commit_to {
                                    m.push(("commit_to".into(), Value::scalar(c)));
                                }
                                if let Some(c) = &i.config_from {
                                    m.push(("config_from".into(), Value::scalar(c)));
                                }
                                Value::Map(m)
                            })
                            .collect(),
                    ),
                ),
            ]),
            Session::Error(e) => {
                let (layer, tag) = crate::error::of_code(e.code.as_str());
                let mut m = vec![
                    t("error"),
                    ("code".into(), Value::scalar(e.code.as_str())),
                    ("layer".into(), Value::scalar(layer.as_str())),
                    ("error_tag".into(), Value::scalar(tag)),
                    ("message".into(), Value::scalar(&e.message)),
                ];
                if let Some(r) = e.supported {
                    m.push(("supported".into(), range_value(r)));
                }
                Value::Map(m)
            }
            Session::Ping { mid } => {
                let mut m = vec![t("ping")];
                if let Some(mid) = mid {
                    m.push(("mid".into(), Value::scalar(mid)));
                }
                Value::Map(m)
            }
        }
    }

    /// The message as wire YAML text.
    pub(crate) fn to_text(&self) -> String {
        wire::emit(&self.to_value())
    }

    /// Read a session message. A text that is not wire YAML, has no known
    /// `type` or has bad fields gives the error code to answer with.
    pub(crate) fn from_text(text: &str, limits: &Limits) -> Result<Session, Invalid> {
        let v = wire::parse(text, limits)
            .map_err(|e: Rejected| Invalid::new(ErrorCode::BadRequest, e.to_string()))?;
        Session::from_value(&v)
    }

    /// Read a session message from a parsed value.
    pub(crate) fn from_value(v: &Value) -> Result<Session, Invalid> {
        let ty = v
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| Invalid::new(ErrorCode::BadRequest, "`type` is missing"))?;
        match ty {
            "hello" => hello_from(v)
                .map(Session::Hello)
                .map_err(|e| Invalid::new(ErrorCode::BadHello, e)),
            "welcome" => welcome_from(v)
                .map(Session::Welcome)
                .map_err(|e| Invalid::new(ErrorCode::BadRequest, e)),
            "error" => error_from(v)
                .map(Session::Error)
                .map_err(|e| Invalid::new(ErrorCode::BadRequest, e)),
            "ping" => {
                let Value::Map(m) = v else { unreachable!() };
                if let Some((k, _)) = m.iter().find(|(k, _)| k != "type" && k != "mid") {
                    return Err(Invalid::new(
                        ErrorCode::BadRequest,
                        format!("`ping` has no field `{k}`"),
                    ));
                }
                let mid = optional_number(v, "mid")
                    .map_err(|e| Invalid::new(ErrorCode::BadRequest, e))?;
                Ok(Session::Ping { mid })
            }
            other => Err(Invalid::new(
                ErrorCode::UnknownType,
                format!("unknown message type `{other}`"),
            )),
        }
    }
}

/// What the hub offers and allows.
#[derive(Clone, Debug)]
pub(crate) struct HubConfig {
    pub hub_id: String,
    pub proto: Range,
    /// Codecs the hub supports.
    pub codecs: Vec<String>,
    pub lease_default_ms: u64,
    pub lease_min_ms: u64,
    pub lease_max_ms: u64,
    pub heartbeat_ms: u64,
    /// For this time after its start, the hub does not let an owner registration wait
    /// (docs/preempt-design.md).
    pub preempt_grace_ms: u64,
    /// The shortest time between two refreshes of a path (docs/pull-read-design.md).
    pub refresh_min_ms: u64,
    /// How long the owners have to examine and apply a change, if the request gives no
    /// time (docs/transaction-design.md).
    pub txn_timeout_ms: u64,
    pub max_frame: usize,
    pub features: Vec<String>,
    pub datastores: Vec<Datastore>,
}

impl Default for HubConfig {
    fn default() -> Self {
        HubConfig {
            hub_id: "hub.1".into(),
            proto: Range { min: 1, max: 1 },
            codecs: vec!["yaml".into()],
            lease_default_ms: 10_000,
            lease_min_ms: 1_000,
            lease_max_ms: 60_000,
            heartbeat_ms: 3_000,
            preempt_grace_ms: 10_000,
            refresh_min_ms: 100,
            txn_timeout_ms: 4_000,
            max_frame: STANDARD_MAX_FRAME,
            features: Vec::new(),
            datastores: Vec::new(),
        }
    }
}

/// Choose what the connection will use. `peer_id` is the id the hub issued
/// for this peer. The hub picks the highest common protocol version, the
/// peer's first codec that it supports, a lease inside its bounds, the smaller
/// frame limit and the features both have.
pub(crate) fn negotiate(hello: &Hello, hub: &HubConfig, peer_id: &str) -> Result<Welcome, Failure> {
    let top = hello.proto.max.min(hub.proto.max);
    let low = hello.proto.min.max(hub.proto.min);
    if top < low {
        return Err(Failure {
            code: ErrorCode::UnsupportedVersion,
            message: format!(
                "hub supports proto {}..{}, peer {}..{}",
                hub.proto.min, hub.proto.max, hello.proto.min, hello.proto.max
            ),
            supported: Some(hub.proto),
        });
    }
    let codec = hello
        .codecs
        .iter()
        .find(|c| hub.codecs.contains(c))
        .ok_or_else(|| {
            Failure::new(
                ErrorCode::NoCommonCodec,
                format!("hub supports {}", hub.codecs.join(", ")),
            )
        })?;
    let lease_ms = hello
        .lease_ms
        .unwrap_or(hub.lease_default_ms)
        .clamp(hub.lease_min_ms, hub.lease_max_ms);
    Ok(Welcome {
        proto: top,
        codec: codec.clone(),
        peer_id: peer_id.to_owned(),
        lease_ms,
        heartbeat_ms: hub.heartbeat_ms,
        max_frame: hello.max_frame.min(hub.max_frame),
        features: hello
            .features
            .iter()
            .filter(|f| hub.features.contains(f))
            .cloned()
            .collect(),
        hub_id: hub.hub_id.clone(),
        hub_state: "active".into(),
        datastores: hub.datastores.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello() -> Hello {
        Hello {
            proto: Range { min: 1, max: 1 },
            name: "fan-agent".into(),
            roles: vec![Role::Provider, Role::Consumer],
            codecs: vec!["yaml".into()],
            lease_ms: Some(10_000),
            max_frame: 16 * 1024 * 1024,
            features: vec![],
        }
    }

    fn welcome() -> Welcome {
        Welcome {
            proto: 1,
            codec: "yaml".into(),
            peer_id: "fan-agent.7f3a".into(),
            lease_ms: 10_000,
            heartbeat_ms: 3_000,
            max_frame: 16 * 1024 * 1024,
            features: vec![],
            hub_id: "hub-a.17".into(),
            hub_state: "active".into(),
            datastores: vec![
                Datastore {
                    name: "main".into(),
                    write_permission: "owner".into(),
                    schema: None,
                    content: "all".into(),
                    config_from: None,
                    message_defaults: "keep".into(),
                    commit_to: None,
                },
                Datastore {
                    name: "running".into(),
                    write_permission: "any".into(),
                    schema: Some("device".into()),
                    content: "config".into(),
                    config_from: Some("main".into()),
                    message_defaults: "add".into(),
                    commit_to: Some("running".into()),
                },
            ],
        }
    }

    fn read(text: &str) -> Result<Session, Invalid> {
        Session::from_text(text, &Limits::default())
    }

    #[test]
    fn every_session_message_survives_writing_and_reading() {
        let all = [
            Session::Hello(hello()),
            Session::Hello(Hello {
                lease_ms: None,
                features: vec!["fragment".into()],
                ..hello()
            }),
            Session::Welcome(welcome()),
            Session::Error(Failure {
                code: ErrorCode::UnsupportedVersion,
                message: "hub supports proto 2..3".into(),
                supported: Some(Range { min: 2, max: 3 }),
            }),
            Session::Error(Failure::new(ErrorCode::BadHello, "a: b")),
            Session::Ping { mid: None },
            Session::Ping { mid: Some(12) },
        ];
        for m in all {
            let text = m.to_text();
            assert_eq!(read(&text).unwrap(), m, "{text}");
        }
    }

    #[test]
    fn the_hello_of_the_design_document_is_read() {
        let h = read(
            "type: hello\nproto:\n  min: 1\n  max: 1\nname: fan-agent\nroles:\n  - provider\n  - consumer\n\
             codecs:\n  - yaml\nlease_ms: 10000\nmax_frame: 16777216\nfeatures: []\n",
        )
        .unwrap();
        assert_eq!(h, Session::Hello(hello()));
    }

    #[test]
    fn a_hello_with_unknown_fields_is_read_and_the_fields_are_ignored() {
        let text = format!(
            "{}auth: secret\nfuture: {{a: 1}}\n",
            Session::Hello(hello()).to_text()
        );
        assert_eq!(read(&text).unwrap(), Session::Hello(hello()));
    }

    #[test]
    fn a_bad_hello_is_refused_with_bad_hello() {
        let good = Session::Hello(hello()).to_value();
        let with = |key: &str, v: Option<Value>| {
            let Value::Map(m) = &good else { unreachable!() };
            let mut m: Vec<_> = m.iter().filter(|(k, _)| k != key).cloned().collect();
            if let Some(v) = v {
                m.push((key.to_string(), v));
            }
            Session::from_value(&Value::Map(m))
        };
        for (key, v) in [
            ("name", None),
            ("name", Some(Value::scalar(""))),
            ("name", Some(Value::scalar("x".repeat(MAX_NAME + 1)))),
            ("name", Some(Value::scalar("a\nb"))),
            ("proto", None),
            (
                "proto",
                Some(Value::Map(vec![
                    ("min".into(), Value::scalar(3)),
                    ("max".into(), Value::scalar(2)),
                ])),
            ),
            ("proto", Some(Value::scalar("1"))),
            ("roles", Some(Value::List(vec![]))),
            ("roles", Some(Value::List(vec![Value::scalar("spy")]))),
            ("codecs", Some(Value::List(vec![]))),
            ("max_frame", None),
            ("max_frame", Some(Value::scalar("12"))),
            ("max_frame", Some(Value::scalar("big"))),
            ("lease_ms", Some(Value::scalar("-5"))),
        ] {
            let e = with(key, v.clone()).unwrap_err();
            assert_eq!(e.code, ErrorCode::BadHello, "{key} {v:?}: {}", e.message);
        }
    }

    #[test]
    fn messages_that_are_not_session_messages_get_the_matching_code() {
        assert_eq!(
            read("type: dance\n").unwrap_err().code,
            ErrorCode::UnknownType
        );
        assert_eq!(read("name: x\n").unwrap_err().code, ErrorCode::BadRequest);
        assert_eq!(read("[1, 2]").unwrap_err().code, ErrorCode::BadRequest);
        assert_eq!(
            read("type: ping\nextra: 1\n").unwrap_err().code,
            ErrorCode::BadRequest
        );
        assert_eq!(
            read("type: ping\nmid: x\n").unwrap_err().code,
            ErrorCode::BadRequest
        );
        assert_eq!(
            read("type: [hello\n").unwrap_err().code,
            ErrorCode::BadRequest
        );
        assert_eq!(
            read("type: error\ncode: made_up\n").unwrap_err().code,
            ErrorCode::BadRequest
        );
        assert_eq!(
            read("type: welcome\nproto: 1\n").unwrap_err().code,
            ErrorCode::BadRequest
        );
        // A message the wire subset refuses is refused whatever its type.
        assert_eq!(
            read("type: ping\ntype: ping\n").unwrap_err().code,
            ErrorCode::BadRequest
        );
        assert_eq!(
            read("type: &a ping\n").unwrap_err().code,
            ErrorCode::BadRequest
        );
    }

    #[test]
    fn the_hub_picks_the_highest_common_version_and_the_first_common_codec() {
        let hub = HubConfig {
            proto: Range { min: 1, max: 3 },
            codecs: vec!["yaml".into(), "json".into()],
            ..HubConfig::default()
        };
        let h = Hello {
            proto: Range { min: 2, max: 5 },
            codecs: vec!["cbor".into(), "json".into(), "yaml".into()],
            ..hello()
        };
        let w = negotiate(&h, &hub, "fan-agent.1").unwrap();
        assert_eq!(w.proto, 3);
        assert_eq!(w.codec, "json");
        assert_eq!(w.peer_id, "fan-agent.1");
        assert_eq!(w.hub_state, "active");
    }

    #[test]
    fn no_common_version_or_codec_is_refused() {
        let hub = HubConfig {
            proto: Range { min: 2, max: 3 },
            ..HubConfig::default()
        };
        let e = negotiate(&hello(), &hub, "x.1").unwrap_err();
        assert_eq!(e.code, ErrorCode::UnsupportedVersion);
        assert_eq!(e.supported, Some(Range { min: 2, max: 3 }));
        // The refusal is itself a valid message.
        let text = Session::Error(e.clone()).to_text();
        assert_eq!(read(&text).unwrap(), Session::Error(e));

        let h = Hello {
            codecs: vec!["cbor".into()],
            ..hello()
        };
        let e = negotiate(&h, &HubConfig::default(), "x.1").unwrap_err();
        assert_eq!(e.code, ErrorCode::NoCommonCodec);
    }

    #[test]
    fn lease_frame_and_features_are_settled_by_the_hub() {
        let hub = HubConfig {
            features: vec!["fragment".into(), "compress".into()],
            max_frame: 1 << 20,
            ..HubConfig::default()
        };
        let mut h = hello();
        h.features = vec!["compress".into(), "telepathy".into()];
        // Inside the bounds the peer's value stays; outside it is moved to the bound.
        h.lease_ms = Some(5_000);
        assert_eq!(negotiate(&h, &hub, "a.1").unwrap().lease_ms, 5_000);
        h.lease_ms = Some(10);
        assert_eq!(negotiate(&h, &hub, "a.1").unwrap().lease_ms, 1_000);
        h.lease_ms = Some(10_000_000);
        assert_eq!(negotiate(&h, &hub, "a.1").unwrap().lease_ms, 60_000);
        h.lease_ms = None;
        let w = negotiate(&h, &hub, "a.1").unwrap();
        assert_eq!(w.lease_ms, 10_000);
        // The smaller frame limit, and only the features both have.
        assert_eq!(w.max_frame, 1 << 20);
        assert_eq!(w.features, vec!["compress".to_string()]);
        h.max_frame = 4096;
        assert_eq!(negotiate(&h, &hub, "a.1").unwrap().max_frame, 4096);
    }
}
