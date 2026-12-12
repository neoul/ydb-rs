//! Delivery: events to subscribers, and calls to the owner of a path.

use super::*;

impl Hub {
    pub(super) fn event(
        &mut self,
        out: &mut Vec<Out>,
        peer: &str,
        datastore: &str,
        path: &str,
        payload: Option<Value>,
        now: Instant,
    ) -> Result<(), (Code, String)> {
        self.known(datastore)?;
        let p = path::parse_path(path).map_err(|e| (Code::BadRequest, e))?;
        self.may_write(peer, datastore, &p)?;
        let targets: Vec<(u64, u64)> = self
            .subs
            .matching(datastore, &p)
            .map(|s| (s.conn, s.id))
            .collect();
        for (conn, sub) in targets {
            let m = Message::Event {
                id: None,
                datastore: datastore.to_owned(),
                path: path.to_owned(),
                payload: payload.clone(),
                sub: Some(sub),
            };
            self.send(out, conn, &m, now);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn request(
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
            hub.send(out, conn, &error_reply(id, true, code, msg), now);
        };
        if let Err((c, m)) = self.known(datastore) {
            return refuse(self, out, c, m);
        }
        let p = match path::parse_path(path_text) {
            Ok(p) => p,
            Err(e) => return refuse(self, out, Code::BadRequest, e),
        };
        let timeout = timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if timeout == 0 || timeout > MAX_TIMEOUT_MS {
            return refuse(
                self,
                out,
                Code::BadRequest,
                format!("`timeout_ms` must be 1..{MAX_TIMEOUT_MS}"),
            );
        }
        let Some(owner) = self.claims.owner(datastore, &p).map(|c| c.peer.clone()) else {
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
        let entry = Pending {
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
                    Code::BadRequest,
                    format!("request {id} is already pending"),
                )
            }
            Err(Refused::Busy) => {
                return refuse(self, out, Code::Busy, "too many pending requests".into())
            }
            Ok(()) => {}
        }
        let m = Message::Request {
            id,
            from: Some(peer.to_owned()),
            datastore: datastore.to_owned(),
            path: path_text.to_owned(),
            timeout_ms: Some(timeout),
            payload,
        };
        self.send(out, owner_conn, &m, now);
    }

    pub(super) fn response(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        to: Option<String>,
        reply: Reply,
        now: Instant,
    ) {
        let Some(to) = to else {
            log::debug!("ydb hub: response without `to` dropped");
            return;
        };
        match self.reqs.get(&to, reply.id) {
            Some(p) if p.owner_conn == conn => {}
            _ => {
                log::debug!("ydb hub: response {} for {to} dropped (no such request, or not from its owner)", reply.id);
                return;
            }
        }
        let p = self.reqs.remove(&to, reply.id).expect("just found");
        self.send(
            out,
            p.requester_conn,
            &Message::Response {
                to: None,
                reply,
                stale: Vec::new(),
            },
            now,
        );
    }

    pub(super) fn cancel(&mut self, out: &mut Vec<Out>, peer: &str, id: u64, now: Instant) {
        if let Some(p) = self.reqs.remove(peer, id) {
            let m = Message::Cancel {
                id,
                from: Some(peer.to_owned()),
            };
            self.send(out, p.owner_conn, &m, now);
        }
    }
}
