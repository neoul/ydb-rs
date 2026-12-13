//! Results that the library owns and a `_free` function returns. Each is a C struct with,
//! behind it, the memory that its pointers name.

use std::ffi::{c_char, CString};

use ydb::{Content, DatastoreInfo, Incoming, PeerSummary};

use super::abi::*;
use super::c_string;

/// The strings of one result. A `CString` keeps its bytes in place when it moves.
#[derive(Default)]
pub(crate) struct Arena(Vec<CString>);

impl Arena {
    pub(crate) fn text(&mut self, s: &str) -> *const c_char {
        let c = c_string(s);
        let p = c.as_ptr();
        self.0.push(c);
        p
    }

    pub(crate) fn opt(&mut self, s: Option<&str>) -> *const c_char {
        s.map_or(std::ptr::null(), |s| self.text(s))
    }
}

/// A C struct `H`, and what it points into. `H` is first, so a pointer to it is a pointer
/// to the whole.
#[repr(C)]
pub(crate) struct Owned<H, K> {
    head: H,
    _strings: Arena,
    _keep: K,
}

impl<H, K> Owned<H, K> {
    pub(crate) fn new(head: H, strings: Arena, keep: K) -> Owned<H, K> {
        Owned {
            head,
            _strings: strings,
            _keep: keep,
        }
    }

    pub(crate) fn head(&self) -> &H {
        &self.head
    }

    fn give(self) -> *mut H {
        Box::into_raw(Box::new(self)).cast()
    }
}

/// Free a result that [`Owned::give`] made with the same `K`.
pub(crate) unsafe fn free<H, K>(p: *mut H) {
    if !p.is_null() {
        drop(Box::from_raw(p.cast::<Owned<H, K>>()));
    }
}

pub(crate) fn content(c: &Content) -> *mut ydbx_content {
    let mut a = Arena::default();
    let stale: Vec<_> = c.stale.iter().map(|s| a.text(s)).collect();
    let head = ydbx_content {
        yaml: a.opt(c.yaml.as_deref()),
        stale: stale.as_ptr(),
        stale_count: stale.len(),
        version: a.text(&c.version),
    };
    Owned::new(head, a, stale).give()
}

pub(crate) fn events(list: &[Incoming]) -> *mut ydbx_events {
    use ydbx_event_kind::*;
    let mut a = Arena::default();
    let mut items = Vec::with_capacity(list.len());
    for i in list {
        let null = std::ptr::null();
        let mut e = ydbx_event {
            kind: YDBX_EVENT_SYNCED,
            sub: 0,
            id: 0,
            timeout_ms: 0,
            from: null,
            datastore: null,
            path: null,
            yaml: null,
            code: null,
            message: null,
        };
        match i {
            Incoming::Change { sub, path, yaml } => {
                e.kind = YDBX_EVENT_CHANGE;
                e.sub = *sub;
                e.path = a.text(path);
                e.yaml = a.opt(yaml.as_deref());
            }
            Incoming::Event { sub, path, yaml } => {
                e.kind = YDBX_EVENT_EVENT;
                e.sub = *sub;
                e.path = a.text(path);
                e.yaml = a.opt(yaml.as_deref());
            }
            Incoming::Stale { sub, path } => {
                e.kind = YDBX_EVENT_STALE;
                e.sub = *sub;
                e.path = a.text(path);
            }
            Incoming::Synced { sub } => e.sub = *sub,
            Incoming::Call(c) => {
                e.kind = YDBX_EVENT_CALL;
                e.id = c.id;
                e.timeout_ms = c.timeout_ms;
                e.from = a.text(&c.from);
                e.datastore = a.text(&c.datastore);
                e.path = a.text(&c.path);
                e.yaml = a.opt(c.payload.as_deref());
            }
            Incoming::Cancelled { from, id } => {
                e.kind = YDBX_EVENT_CANCELLED;
                e.id = *id;
                e.from = a.text(from);
            }
            // the C functions do not use `Peer::start` yet
            Incoming::Reply { .. } => continue,
            Incoming::Error { code, message } => {
                e.kind = YDBX_EVENT_ERROR;
                e.code = a.text(code);
                e.message = a.text(message);
            }
        }
        items.push(e);
    }
    let head = ydbx_events {
        items: items.as_ptr(),
        count: items.len(),
    };
    Owned::new(head, a, items).give()
}

pub(crate) fn datastores(list: &[DatastoreInfo]) -> *mut ydbx_datastores {
    let mut a = Arena::default();
    let items: Vec<_> = list
        .iter()
        .map(|d| ydbx_datastore {
            name: a.text(&d.name),
            write_permission: a.text(&d.write_permission),
            schema: a.opt(d.schema.as_deref()),
            content: a.text(&d.content),
            config_from: a.opt(d.config_from.as_deref()),
            message_defaults: a.text(&d.message_defaults),
            commit_to: a.opt(d.commit_to.as_deref()),
        })
        .collect();
    let head = ydbx_datastores {
        items: items.as_ptr(),
        count: items.len(),
    };
    Owned::new(head, a, items).give()
}

/// The arrays of a list of peers.
pub(crate) type PeerItems = (
    Vec<ydbx_peer_summary>,
    Vec<(Vec<*const c_char>, Vec<ydbx_pair>)>,
);

pub(crate) fn peers(list: &[PeerSummary]) -> *mut ydbx_peers {
    let mut a = Arena::default();
    let parts: Vec<(Vec<*const c_char>, Vec<ydbx_pair>)> = list
        .iter()
        .map(|p| {
            let roles = p.roles.iter().map(|r| a.text(r)).collect();
            let info = p
                .info
                .iter()
                .map(|(n, v)| ydbx_pair {
                    name: a.text(n),
                    value: a.text(v),
                })
                .collect();
            (roles, info)
        })
        .collect();
    let items: Vec<_> = list
        .iter()
        .zip(&parts)
        .map(|(p, (roles, info))| ydbx_peer_summary {
            id: a.text(&p.id),
            name: a.text(&p.name),
            roles: roles.as_ptr(),
            role_count: roles.len(),
            transport: a.text(&p.transport),
            info: info.as_ptr(),
            info_count: info.len(),
        })
        .collect();
    let head = ydbx_peers {
        items: items.as_ptr(),
        count: items.len(),
    };
    Owned::new(head, a, (items, parts)).give()
}
