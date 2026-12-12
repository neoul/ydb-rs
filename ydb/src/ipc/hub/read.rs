//! Reading: `get`, subscriptions and the notifications to subscribers.

use super::*;

/// The stale marks of `datastore` that touch `path`.
fn s_marks(
    stores: &HashMap<String, Box<dyn Backend>>,
    datastore: &str,
    path: &[String],
) -> Vec<Vec<String>> {
    stores
        .get(datastore)
        .map(|s| s.stale_marks(path))
        .unwrap_or_default()
}

impl Hub {
    pub(super) fn notify_stale(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        path: &[String],
        now: Instant,
    ) {
        let targets: Vec<(u64, u64)> = self
            .subs
            .matching(datastore, path)
            .map(|s| (s.conn, s.id))
            .collect();
        for (conn, sub) in targets {
            let m = Message::Stale {
                datastore: datastore.to_owned(),
                path: path::to_string(path),
                sub,
            };
            self.send(out, conn, &m, now);
        }
    }

    /// Tell every subscriber a change concerns.
    pub(super) fn notify(
        &mut self,
        out: &mut Vec<Out>,
        datastore: &str,
        path: &[String],
        op: Op,
        payload: Option<Value>,
        now: Instant,
    ) {
        let targets: Vec<(u64, u64)> = self
            .subs
            .matching(datastore, path)
            .map(|s| (s.conn, s.id))
            .collect();
        for (conn, sub) in targets {
            let m = Message::State {
                id: None,
                ack: Ack::Back2Back,
                datastore: datastore.to_owned(),
                path: path::to_string(path),
                op,
                payload: payload.clone(),
                sub: Some(sub),
                ignore: false,
            };
            self.send(out, conn, &m, now);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn subscribe(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: u64,
        datastore: &str,
        pattern: &str,
        initial: bool,
        now: Instant,
    ) {
        let r = self.known(datastore).and_then(|_| {
            let pat = path::parse_pattern(pattern).map_err(|e| (Code::BadRequest, e))?;
            let sub = Sub {
                conn,
                id,
                datastore: datastore.to_owned(),
                pattern: pat,
            };
            let root = sub.root();
            if self.subs.add(sub) {
                Ok(root)
            } else {
                Err((Code::BadRequest, format!("subscription {id} exists")))
            }
        });
        match r {
            Err(e) => self.ack(out, conn, Some(id), Err(e), now),
            Ok(root) => {
                self.ack(out, conn, Some(id), Ok(None), now);
                if initial {
                    let s = self.stores.get_mut(datastore).expect("known datastore");
                    if let Some(v) = s.get(&root) {
                        let m = Message::State {
                            id: None,
                            ack: Ack::Back2Back,
                            datastore: datastore.to_owned(),
                            path: path::to_string(&root),
                            op: Op::Merge,
                            payload: Some(v),
                            sub: Some(id),
                            ignore: false,
                        };
                        self.send(out, conn, &m, now);
                    }
                    // A new subscriber must learn which data is stale (the live
                    // `stale` message reaches only those who subscribed before).
                    for mark in s_marks(&self.stores, datastore, &root) {
                        if self
                            .subs
                            .matching(datastore, &mark)
                            .any(|s| s.conn == conn && s.id == id)
                        {
                            let m = Message::Stale {
                                datastore: datastore.to_owned(),
                                path: path::to_string(&mark),
                                sub: id,
                            };
                            self.send(out, conn, &m, now);
                        }
                    }
                }
                self.send(out, conn, &Message::Synced { sub: id }, now);
            }
        }
    }

    /// Answer `get`: the content that the hub holds at `path`, and the stale paths that
    /// touch it. Any peer may read; no owner is asked.
    pub(super) fn get(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: u64,
        datastore: &str,
        path_text: &str,
        now: Instant,
    ) {
        let r = self
            .known(datastore)
            .and_then(|_| path::parse_path(path_text).map_err(|e| (Code::BadRequest, e)));
        let p = match r {
            Ok(p) => p,
            Err((c, m)) => {
                self.send(out, conn, &error_reply(id, true, c, m), now);
                return;
            }
        };
        let stale = s_marks(&self.stores, datastore, &p)
            .iter()
            .map(|m| path::to_string(m))
            .collect();
        let s = self.stores.get_mut(datastore).expect("known datastore");
        let reply = Reply {
            id,
            response: true,
            result: Ok(s.get(&p)),
        };
        let m = Message::Response {
            to: None,
            reply,
            stale,
        };
        let bytes = m.to_bytes();
        if bytes.len() > self.cfg.max_frame {
            let msg = format!("the answer is larger than {} bytes", self.cfg.max_frame);
            self.send(
                out,
                conn,
                &error_reply(id, true, Code::BadRequest, msg),
                now,
            );
            return;
        }
        self.send_bytes(out, conn, bytes, now);
    }

    /// Answer `peers`: all the peers, or those called `name`.
    pub(super) fn list_peers(
        &mut self,
        out: &mut Vec<Out>,
        conn: u64,
        id: u64,
        name: Option<String>,
        now: Instant,
    ) {
        let list: Vec<Value> = self
            .dir
            .list()
            .into_iter()
            .filter(|p| name.as_ref().is_none_or(|n| p.name == *n))
            .map(|p| p.describe())
            .collect();
        let reply = Reply {
            id,
            response: true,
            result: Ok(Some(Value::Map(vec![("peers".into(), Value::List(list))]))),
        };
        let m = Message::Response {
            to: None,
            reply,
            stale: Vec::new(),
        };
        self.send(out, conn, &m, now);
    }
}
