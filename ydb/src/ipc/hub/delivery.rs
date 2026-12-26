//! Delivery: events to subscribers, and calls to the owner of a path.

use super::operation::Part;
use super::*;
use crate::ipc::message::{complete, Fault};

impl Hub {
    pub(super) fn event(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        path: &str,
        payload: Option<Value>,
        now: Instant,
    ) -> Result<(), Fault> {
        self.known(datastore)?;
        let p = path::parse_path(path).map_err(|e| (Code::BadValue, e))?;
        self.may_write(peer, datastore, &p, true)?;
        let payload = self.check_message(datastore, &p, Part::Event, payload.as_ref())?;
        let targets: Vec<(u64, u64)> = self
            .subs
            .matching(datastore, &p)
            .map(|s| (s.conn, s.id))
            .collect();
        for (conn, sub) in targets {
            let notice = Notice::Event {
                datastore: datastore.to_owned(),
                path: self.shown(datastore, &p),
                payload: payload.clone(),
            };
            let m = Message::Notify { reg: sub, notice };
            self.send(out, conn, &m, now);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn call(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        peer: &str,
        id: u64,
        datastore: &str,
        path_text: &str,
        timeout_ms: Option<u64>,
        payload: Option<Value>,
        now: Instant,
    ) {
        let refuse = |hub: &mut Hub, out: &mut Vec<Out>, code, msg: String| {
            hub.send(out, conn, &reply_to(id, Err((code, msg).into())), now);
        };
        if let Err((c, m)) = self.known(datastore) {
            return refuse(self, out, c, m);
        }
        let p = match path::parse_path(path_text) {
            Ok(p) => p,
            Err(e) => return refuse(self, out, Code::BadValue, e),
        };
        let timeout = timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if timeout == 0 || timeout > MAX_TIMEOUT_MS {
            return refuse(
                self,
                out,
                Code::BadValue,
                format!("`timeout_ms` must be 1..{MAX_TIMEOUT_MS}"),
            );
        }
        // Only an owner with `call` takes part. The owner with the most exact path gets the
        // call, with a pattern or without one (docs/ipc-design.md).
        let owner = self.owner_regs.call_owner(datastore, &p);
        let owner = owner.map(|c| (c.peer.clone(), c.reg));
        let Some((owner, reg)) = owner else {
            return refuse(
                self,
                out,
                Code::NoOwner,
                format!("nobody owns `{path_text}`"),
            );
        };
        let Some(&owner_conn) = self.by_peer.get(&owner) else {
            return refuse(self, out, Code::OwnerLost, "the owner is gone".into());
        };
        let payload = match self.check_message(datastore, &p, Part::Input, payload.as_ref()) {
            Ok(payload) => payload,
            Err(f) => return self.send(out, conn, &reply_to(id, Err(f)), now),
        };
        let m = Message::Request {
            id: Some(id),
            from: Some(peer.to_owned()),
            op: Operation::Call {
                reg: Some(reg),
                datastore: datastore.to_owned(),
                path: self.shown(datastore, &p),
                timeout_ms: Some(timeout),
                payload,
            },
        };
        let bytes = m.to_bytes();
        let max = self.frame_limit(owner_conn);
        if bytes.len() > max {
            let msg = format!("the call is larger than {max} bytes, the limit of the owner");
            return refuse(self, out, Code::BadValue, msg);
        }
        let entry = Pending {
            datastore: datastore.to_owned(),
            path: p,
            from: peer.to_owned(),
            id,
            owner: owner.clone(),
            owner_conn,
            requester_conn: conn,
            deadline: now + Duration::from_millis(timeout),
        };
        match self.reqs.add(entry) {
            Err(Refused::Duplicate) => {
                return refuse(
                    self,
                    out,
                    Code::BadValue,
                    format!("request {id} is already pending"),
                )
            }
            Err(Refused::Busy) => {
                return refuse(self, out, Code::Busy, "too many pending requests".into())
            }
            Ok(()) => {}
        }
        self.send_bytes(out, owner_conn, bytes, now);
    }

    /// The reply of an owner to a call, forwarded to the requester.
    pub(super) fn answer(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        to: String,
        reply: Reply,
        now: Instant,
    ) {
        if to == self.cfg.hub_id && self.refreshes.has(reply.id) {
            return self.refresh_answered(out, conn, reply, now);
        }
        if to == self.cfg.hub_id && self.loads.has(reply.id) {
            return self.load_answered(out, conn, reply, now);
        }
        if to == self.cfg.hub_id && self.facts.has(reply.id) {
            return self.fact_answered(conn, reply);
        }
        if to == self.cfg.hub_id && !self.txns.has(reply.id) {
            log::debug!(
                "ydb hub: reply {} came after the end of its request",
                reply.id
            );
            return;
        }
        // only the data of an owner can have the tag of a list
        let tagged = |v: &Option<Value>| v.as_ref().is_some_and(Value::has_tag);
        if reply.result.as_ref().is_ok_and(tagged) {
            let text = crate::ipc::wire::Rejected::Tag.to_string();
            return self.protocol_error(out, conn, ErrorCode::BadRequest, &text, now);
        }
        if to == self.cfg.hub_id && self.txns.has(reply.id) {
            let detail = reply.detail;
            let result = reply.result.map(|_| ()).map_err(|(code, message)| Fault {
                code,
                message,
                detail,
            });
            return self.txn_reply(out, conn, reply.id, result, now);
        }
        match self.reqs.get(&to, reply.id) {
            Some(p) if p.owner_conn == conn => {}
            _ => {
                log::debug!(
                    "ydb hub: reply {} for {to} dropped (no such call, or not from its owner)",
                    reply.id
                );
                return;
            }
        }
        let p = self.reqs.remove(&to, reply.id).expect("just found");
        // what the owner says went wrong goes through as it is
        let mut detail = reply.detail;
        let result = match reply.result {
            Ok(payload) => self
                .check_message(&p.datastore, &p.path, Part::Output, payload.as_ref())
                .map_err(|f| {
                    let m = format!("the reply of the owner is not valid: {}", f.message);
                    log::warn!("ydb hub: call {} of {to}: {m}", reply.id);
                    detail = f.detail;
                    (f.code, m)
                }),
            error => error,
        };
        let error = result.as_ref().err().map(|e| e.0);
        let m = Message::Reply {
            to: None,
            reply: Reply {
                version: None,
                id: reply.id,
                result,
                stale: Vec::new(),
                detail: error.map(|code| complete(code, detail)),
                unrefreshed: Vec::new(),
                warnings: Vec::new(),
                metadata: None,
            },
        };
        let bytes = m.to_bytes();
        let max = self.frame_limit(p.requester_conn);
        if bytes.len() > max {
            let msg = format!("the answer is larger than {max} bytes");
            let e = reply_to(p.id, Err((Code::BadValue, msg).into()));
            return self.send(out, p.requester_conn, &e, now);
        }
        self.send_bytes(out, p.requester_conn, bytes, now);
    }

    fn check_message(
        &self,
        datastore: &str,
        path: &[String],
        part: Part,
        payload: Option<&Value>,
    ) -> Result<Option<Value>, Fault> {
        self.stores[datastore].check_message(path, part, payload)
    }

    pub(super) fn cancel(&mut self, out: &mut Vec<Out>, peer: &str, id: u64, now: Instant) {
        if let Some(p) = self.reqs.remove(peer, id) {
            let m = cancel_of(id, peer);
            self.send(out, p.owner_conn, &m, now);
        }
    }
}
