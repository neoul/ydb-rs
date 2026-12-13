//! The schema checks of the messages of `call` and `event` (docs/call-event-design.md).

use super::path::to_string;
use super::store::node_of;
use crate::error::{ErrorDetail, Layer};
use crate::ipc::message::{Code, Fault};
use crate::ipc::wire::Value;
use crate::node::Node;
use crate::path::{Path, Seg};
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
/// this datastore only). The error says why the message is refused.
pub(super) fn check(
    schema: &SchemaSet,
    data: &Node,
    path: &[String],
    part: Part,
    payload: Option<&Value>,
) -> Result<(), Fault> {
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
        Part::Output => {
            // an action can remove the node that it belongs to: nothing to check against
            let parent = op.parent();
            let action = parent
                .segments()
                .first()
                .is_some_and(|s| matches!(s, Seg::Key(_)));
            if action && data.at_path(&parent).is_none() {
                return Ok(());
            }
            schema.validate_output(data, &op, &params, true)
        }
        Part::Event => schema.validate_notification(data, &op, &params, true),
    };
    let issues = issues.map_err(|e| {
        // no such operation, or the node that it belongs to is not there
        let tag = match e {
            crate::Error::NotFound(ref m) if m.contains("data tree") => "data-missing",
            _ => "unknown-element",
        };
        invalid(e.message(), ErrorDetail::new(tag, &at))
    })?;
    match issues.first() {
        None => Ok(()),
        Some(issue) => Err(invalid(issue.message.clone(), ErrorDetail::from(issue))),
    }
}
