//! The schema checks of the messages of `call` and `event` (docs/call-event-design.md).

use super::path::to_string;
use super::store::node_of;
use crate::error::{ErrorDetail, Layer};
use crate::ipc::message::{Code, Fault};
use crate::ipc::wire::Value;
use crate::node::Node;
use crate::path::{Path, Seg};
use crate::schema::xtree::OpPart;
use crate::schema::SchemaSet;

/// Which message is checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Part {
    /// The input of an `rpc` or `action` (RFC 7950 §7.14.2).
    Input,
    /// Its output (§7.14.3).
    Output,
    /// The content of a `notification` (§7.16).
    Event,
}

/// Check `payload` for the operation at `path`, with `data` as what XPath reads (§6.4.1,
/// this datastore only). The error says why the message is refused. With `add`, the result
/// is the payload with the default values in it, if it got any.
pub(super) fn check(
    schema: &SchemaSet,
    data: &Node,
    path: &[String],
    part: Part,
    payload: Option<&Value>,
    add: bool,
) -> Result<Option<Value>, Fault> {
    let at = to_string(path);
    let invalid = |message: String, mut detail: ErrorDetail| {
        // a node that is not there is about the data, each other refusal about the schema
        let code = if detail.layer == Some(Layer::Data)
            && detail.error_tag.as_deref() == Some("data-missing")
        {
            Code::Missing
        } else {
            detail.layer = Some(Layer::Schema);
            Code::Invalid
        };
        Fault {
            code,
            message,
            detail: Some(Box::new(detail)),
        }
    };
    let op = Path::parse(&at)
        .map_err(|e| invalid(e.to_string(), ErrorDetail::new("bad-element", &at)))?;
    let params = match payload {
        Some(v @ Value::Map(_)) => node_of(v),
        None => Node::map(),
        Some(_) => {
            let m = "the payload is not a mapping".into();
            return Err(invalid(m, ErrorDetail::new("bad-element", &at)));
        }
    };
    let issues = match part {
        Part::Input => schema.validate_input(data, &op, &params, true),
        Part::Output => schema.validate_output(data, &op, &params, true),
        Part::Event => schema.validate_notification(data, &op, &params, true),
    };
    // an action can remove the node that it belongs to: nothing to check against
    let action = op
        .parent()
        .segments()
        .first()
        .is_some_and(|s| matches!(s, Seg::Key(_)));
    if part == Part::Output
        && action
        && matches!(&issues, Err(crate::Error::NotFound(m)) if m.contains("data tree"))
    {
        return Ok(payload.cloned());
    }
    let issues = issues.map_err(|e| {
        // no such operation, or the node that it belongs to is not there
        let tag = match e {
            crate::Error::NotFound(ref m) if m.contains("data tree") => "data-missing",
            _ => "unknown-element",
        };
        invalid(e.message(), ErrorDetail::new(tag, &at))
    })?;
    if let Some(issue) = issues.first() {
        return Err(invalid(issue.message.clone(), ErrorDetail::from(issue)));
    }
    if !add {
        return Ok(payload.cloned());
    }
    let op_part = match part {
        Part::Input => OpPart::Input,
        Part::Output => OpPart::Output,
        Part::Event => OpPart::Notification,
    };
    let defaults = schema
        .operation_defaults(data, &op, op_part, &params)
        .map_err(|e| invalid(e.message(), ErrorDetail::new("bad-element", &at)))?;
    if defaults.is_empty() {
        return Ok(payload.cloned());
    }
    let mut full = payload.cloned().unwrap_or(Value::Map(Vec::new()));
    for (below, value) in defaults {
        put(&mut full, &below, value);
    }
    Ok(Some(full))
}

/// Put `value` at `path` below `to`, and make the containers on the way.
fn put(to: &mut Value, path: &[Seg], value: String) {
    let Some((seg, rest)) = path.split_first() else {
        *to = Value::Scalar(value);
        return;
    };
    // what a container or a list is made of
    let empty = || match rest.first() {
        Some(Seg::Index(_)) => Value::List(Vec::new()),
        _ => Value::Map(Vec::new()),
    };
    match (seg, to) {
        (Seg::Key(name), Value::Map(m)) => {
            // a name can be given with its module
            let there = m.iter().position(|(k, _)| {
                k == name || k.split_once(':').is_some_and(|(_, local)| local == name)
            });
            let at = there.unwrap_or_else(|| {
                m.push((name.clone(), empty()));
                m.len() - 1
            });
            put(&mut m[at].1, rest, value);
        }
        (Seg::Index(i), Value::List(l)) => {
            if *i >= l.len() {
                l.push(empty());
            }
            if let Some(entry) = l.get_mut(*i) {
                put(entry, rest, value);
            }
        }
        _ => log::warn!("ydb hub: no place for a default value at {seg:?}"),
    }
}
