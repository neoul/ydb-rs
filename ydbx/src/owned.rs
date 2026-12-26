//! Results that the library owns and a `_free` function returns. Each is a C struct with,
//! behind it, the memory that its pointers name.

use std::ffi::{c_char, CString};

use ydb::{
    Answer, ChangeTrees, Content, DatastoreInfo, DeltaOp, Incoming, PeerSummary, ReplyError,
};

use super::abi::*;
use super::{c_string, Fail};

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

/// What a [`ydbx_content`] keeps: the lists of `stale` and `unrefreshed`.
pub(crate) type ContentLists = (Vec<*const c_char>, Vec<*const c_char>);

pub(crate) fn content(c: &Content) -> *mut ydbx_content {
    let mut a = Arena::default();
    let stale: Vec<_> = c.stale.iter().map(|s| a.text(s)).collect();
    let unrefreshed: Vec<_> = c.unrefreshed.iter().map(|s| a.text(s)).collect();
    let head = ydbx_content {
        yaml: a.opt(c.yaml.as_deref()),
        stale: start(&stale),
        stale_count: stale.len(),
        version: a.text(&c.version),
        unrefreshed: start(&unrefreshed),
        unrefreshed_count: unrefreshed.len(),
    };
    Owned::new(head, a, (stale, unrefreshed)).give()
}

pub(crate) fn trees(t: &ChangeTrees) -> *mut ydbx_trees {
    let mut a = Arena::default();
    let head = ydbx_trees {
        old_yaml: a.opt(t.old.as_deref()),
        new_yaml: a.opt(t.new.as_deref()),
    };
    Owned::new(head, a, ()).give()
}

/// What the replies of one list of events point into.
// boxed, because the structs point at them and a `Vec` moves its items
#[allow(clippy::vec_box)]
#[derive(Default)]
pub(crate) struct Replies {
    heads: Vec<Box<ydbx_reply>>,
    errors: Vec<Box<ydbx_error>>,
    contents: Vec<*mut ydbx_content>,
    peers: Vec<*mut ydbx_peers>,
}

impl Drop for Replies {
    fn drop(&mut self) {
        for c in self.contents.drain(..) {
            // SAFETY: `content` made it, and only this list has it.
            unsafe { free::<_, ContentLists>(c) }
        }
        for p in self.peers.drain(..) {
            // SAFETY: `peers` made it, and only this list has it.
            unsafe { free::<_, PeerItems>(p) }
        }
    }
}

impl Replies {
    fn add(&mut self, a: &mut Arena, result: &Result<Answer, ReplyError>) -> *const ydbx_reply {
        let mut r = Box::new(ydbx_reply {
            status: ydbx_status::YDBX_OK,
            answer: ydbx_answer::YDBX_ANSWER_DONE,
            error: std::ptr::null(),
            content: std::ptr::null(),
            yaml: std::ptr::null(),
            peers: std::ptr::null(),
        });
        match result {
            Ok(Answer::Done) => {}
            Ok(Answer::Content(c)) => {
                let made = content(c);
                self.contents.push(made);
                r.answer = ydbx_answer::YDBX_ANSWER_CONTENT;
                r.content = made;
            }
            Ok(Answer::Call(yaml)) => {
                r.answer = ydbx_answer::YDBX_ANSWER_CALL;
                r.yaml = a.opt(yaml.as_deref());
            }
            Ok(Answer::Peers(list)) => {
                let made = peers(list);
                self.peers.push(made);
                r.answer = ydbx_answer::YDBX_ANSWER_PEERS;
                r.peers = made;
            }
            // No C request asks for them (docs/yang-library-design.md, "Remaining work")
            Ok(Answer::Library(_) | Answer::Module(_)) => {}
            Err(e) => {
                let f = Fail::from(ydb::Error::from(e.clone()));
                let error = Box::new(f.to_c(a));
                r.status = error.status;
                r.error = &*error;
                self.errors.push(error);
            }
        }
        let at = &*r as *const ydbx_reply;
        self.heads.push(r);
        at
    }
}

/// The arrays of a list of events.
pub(crate) type EventItems = (
    Vec<ydbx_event>,
    Replies,
    Vec<Vec<ydbx_delta>>,
    Vec<Vec<ydbx_restore_failure>>,
    Vec<Vec<*const c_char>>,
);

/// If the C library has an event for `i`. It has none for the events of a registration
/// with `loads`, which `ydbx_register` cannot make.
pub(crate) fn is_shown(i: &Incoming) -> bool {
    !matches!(i, Incoming::OwnerLoaded { .. } | Incoming::Ready { .. })
}

/// The events for C: one item for each event of `list` that `is_shown` accepts. The caller
/// removes the other events first, so that the places in the two lists agree.
pub(crate) fn events(list: &[Incoming]) -> *mut ydbx_events {
    use ydbx_event_kind::*;
    let mut a = Arena::default();
    let mut replies = Replies::default();
    // the entries of each check and apply. A `Vec` keeps its items in place when it moves.
    let mut deltas: Vec<Vec<ydbx_delta>> = Vec::new();
    // the failures of each restore, kept in the same way
    let mut failures: Vec<Vec<ydbx_restore_failure>> = Vec::new();
    // the lists of texts of each event, kept in the same way
    let mut texts: Vec<Vec<*const c_char>> = Vec::new();
    let mut items = Vec::with_capacity(list.len());
    for i in list {
        let null = std::ptr::null();
        let mut e = ydbx_event {
            kind: YDBX_EVENT_SYNCED,
            reg: 0,
            id: 0,
            timeout_ms: 0,
            from: null,
            datastore: null,
            path: null,
            yaml: null,
            code: null,
            message: null,
            reply: std::ptr::null(),
            state: 0,
            more: 0,
            back: 0,
            deltas: std::ptr::null(),
            delta_count: 0,
            failures: std::ptr::null(),
            failure_count: 0,
            warnings: std::ptr::null(),
            warning_count: 0,
            initial: 0,
            paths: std::ptr::null(),
            path_count: 0,
        };
        match i {
            Incoming::Change {
                reg,
                path,
                yaml,
                more,
                cause: _,
            } => {
                e.kind = YDBX_EVENT_CHANGE;
                e.more = i32::from(*more);
                e.reg = *reg;
                e.path = a.text(path);
                e.yaml = a.opt(yaml.as_deref());
            }
            Incoming::Event { reg, path, yaml } => {
                e.kind = YDBX_EVENT_EVENT;
                e.reg = *reg;
                e.path = a.text(path);
                e.yaml = a.opt(yaml.as_deref());
            }
            Incoming::Stale { reg, path } => {
                e.kind = YDBX_EVENT_STALE;
                e.reg = *reg;
                e.path = a.text(path);
            }
            Incoming::Synced { reg } => e.reg = *reg,
            Incoming::Call(c) => {
                e.kind = YDBX_EVENT_CALL;
                e.id = c.id;
                e.reg = c.reg;
                e.timeout_ms = c.timeout_ms;
                e.from = a.text(&c.from);
                e.datastore = a.text(&c.datastore);
                e.path = a.text(&c.path);
                e.yaml = a.opt(c.payload.as_deref());
            }
            Incoming::Get(g) => {
                e.kind = YDBX_EVENT_GET;
                e.id = g.id;
                e.reg = g.reg;
                e.timeout_ms = g.timeout_ms;
                e.initial = i32::from(g.initial);
                e.from = a.text(&g.from);
                e.datastore = a.text(&g.datastore);
                // the data that the peer held before it connected again
                e.yaml = a.opt(g.held.as_deref());
                let paths: Vec<*const c_char> = g.paths.iter().map(|p| a.text(p)).collect();
                e.path = paths.first().copied().unwrap_or(std::ptr::null());
                e.paths = start(&paths);
                e.path_count = paths.len();
                texts.push(paths);
            }
            Incoming::LoadResult {
                reg,
                datastore,
                error,
                warnings: list,
            } => {
                e.kind = YDBX_EVENT_LOAD_RESULT;
                e.reg = *reg;
                e.datastore = a.text(datastore);
                if let Some(error) = error {
                    e.code = a.text(&error.code);
                    e.message = a.text(&error.message);
                }
                let text = |w: &ydb::ErrorEntry| a.text(&w.message);
                let entries: Vec<*const c_char> = list.iter().map(text).collect();
                if !entries.is_empty() {
                    e.warnings = start(&entries);
                    e.warning_count = entries.len();
                    texts.push(entries);
                }
            }
            Incoming::Cancelled { from, id } => {
                e.kind = YDBX_EVENT_CANCELLED;
                e.id = *id;
                e.from = a.text(from);
            }
            Incoming::Reply { id, result, .. } => {
                e.kind = YDBX_EVENT_REPLY;
                e.id = *id;
                e.reply = replies.add(&mut a, result);
            }
            Incoming::Owner {
                datastore,
                reg,
                path,
                state,
            } => {
                e.reg = *reg;
                e.kind = YDBX_EVENT_OWNER;
                e.datastore = a.text(datastore);
                e.path = a.text(path);
                // YDBX_OWNER_WAITING and YDBX_OWNER_FIRST. 0 is YDBX_OWNER_NONE.
                e.state = match state {
                    ydb::OwnerState::Waiting => 1,
                    ydb::OwnerState::First => 2,
                };
            }
            Incoming::Check(c) | Incoming::Apply(c) => {
                e.kind = match i {
                    Incoming::Check(_) => YDBX_EVENT_CHECK,
                    _ => YDBX_EVENT_APPLY,
                };
                e.id = c.request.id;
                e.reg = c.request.reg;
                e.timeout_ms = c.request.timeout_ms;
                e.from = a.text(&c.request.from);
                e.datastore = a.text(&c.request.datastore);
                e.path = a.text(&c.request.path);
                e.back = i32::from(c.back);
                let entries: Vec<ydbx_delta> = c
                    .changes
                    .iter()
                    .map(|d| ydbx_delta {
                        op: match d.op {
                            DeltaOp::Created => ydbx_delta_op::YDBX_DELTA_CREATED,
                            DeltaOp::Modified => ydbx_delta_op::YDBX_DELTA_MODIFIED,
                            DeltaOp::Deleted => ydbx_delta_op::YDBX_DELTA_DELETED,
                        },
                        path: a.text(&d.path),
                        old_yaml: a.opt(d.old.as_deref()),
                        new_yaml: a.opt(d.new.as_deref()),
                    })
                    .collect();
                e.deltas = start(&entries);
                e.delta_count = entries.len();
                deltas.push(entries);
            }
            // not shown (`is_shown`)
            Incoming::OwnerLoaded { .. } | Incoming::Ready { .. } => continue,
            Incoming::Lost => e.kind = YDBX_EVENT_LOST,
            Incoming::Connected => e.kind = YDBX_EVENT_CONNECTED,
            Incoming::RestoreFailed { failures: list } => {
                e.kind = YDBX_EVENT_RESTORE_FAILED;
                let entries: Vec<ydbx_restore_failure> = list
                    .iter()
                    .map(|f| ydbx_restore_failure {
                        reg: f.reg,
                        datastore: a.text(&f.datastore),
                        path: a.text(&f.path),
                        code: a.text(&f.code),
                        message: a.text(&f.message),
                    })
                    .collect();
                e.failures = start(&entries);
                e.failure_count = entries.len();
                failures.push(entries);
            }
            Incoming::Error { code, message } => {
                e.kind = YDBX_EVENT_ERROR;
                e.code = a.text(code);
                e.message = a.text(message);
            }
        }
        items.push(e);
    }
    let head = ydbx_events {
        items: start(&items),
        count: items.len(),
    };
    Owned::new(head, a, (items, replies, deltas, failures, texts)).give()
}

pub(crate) fn datastores(list: &[DatastoreInfo]) -> *mut ydbx_datastores {
    let mut a = Arena::default();
    let items: Vec<_> = list
        .iter()
        .map(|d| ydbx_datastore {
            name: a.text(&d.name),
            schema: a.opt(d.schema.as_deref()),
            content: a.text(&d.content),
            config_from: a.opt(d.config_from.as_deref()),
            message_defaults: a.text(&d.message_defaults),
            commit_to: a.opt(d.commit_to.as_deref()),
        })
        .collect();
    let head = ydbx_datastores {
        items: start(&items),
        count: items.len(),
    };
    Owned::new(head, a, items).give()
}

/// The arrays of a list of peers: the peers, and for each one its information, the paths
/// of its registrations and its registrations.
pub(crate) type PeerItems = (
    Vec<ydbx_peer_summary>,
    Vec<Vec<ydbx_pair>>,
    Vec<Vec<Vec<*const c_char>>>,
    Vec<Vec<ydbx_registration_summary>>,
);

/// The start of an array for C: NULL for an empty one. The pointer of an empty `Vec` is not
/// NULL and not valid, and the runtime of Go stops at such a pointer.
fn start<T>(items: &[T]) -> *const T {
    match items.is_empty() {
        true => std::ptr::null(),
        false => items.as_ptr(),
    }
}

pub(crate) fn peers(list: &[PeerSummary]) -> *mut ydbx_peers {
    let mut a = Arena::default();
    let parts: Vec<Vec<ydbx_pair>> = list
        .iter()
        .map(|p| {
            p.info
                .iter()
                .map(|(n, v)| ydbx_pair {
                    name: a.text(n),
                    value: a.text(v),
                })
                .collect()
        })
        .collect();
    let paths: Vec<Vec<Vec<*const c_char>>> = list
        .iter()
        .map(|p| {
            let of_one = |r: &ydb::RegistrationSummary| r.paths.iter().map(|t| a.text(t)).collect();
            p.registrations.iter().map(of_one).collect()
        })
        .collect();
    let bit = |on: bool, b: u32| if on { b } else { 0 };
    let regs: Vec<Vec<ydbx_registration_summary>> = list
        .iter()
        .zip(&paths)
        .map(|(p, paths)| {
            let one = |(r, paths): (&ydb::RegistrationSummary, &Vec<*const c_char>)| {
                let handle = |h: &ydb::Handle| match h {
                    ydb::Handle::Call => YDBX_HANDLE_CALL,
                    ydb::Handle::Check => YDBX_HANDLE_CHECK,
                };
                ydbx_registration_summary {
                    reg: r.reg,
                    datastore: a.text(&r.datastore),
                    paths: start(paths),
                    path_count: paths.len(),
                    roles: bit(r.subscriber, YDBX_ROLE_SUBSCRIBER) | bit(r.owner, YDBX_ROLE_OWNER),
                    handles: r.handles.iter().map(handle).fold(0, |all, h| all | h),
                    priority: r.priority,
                    refresh_ms: r.refresh.map_or(0, |d| d.as_millis() as u64),
                }
            };
            p.registrations.iter().zip(paths).map(one).collect()
        })
        .collect();
    let items: Vec<_> = list
        .iter()
        .zip(parts.iter().zip(&regs))
        .map(|(p, (info, regs))| ydbx_peer_summary {
            id: a.text(&p.id),
            name: a.text(&p.name),
            transport: a.text(&p.transport),
            info: start(info),
            info_count: info.len(),
            registrations: start(regs),
            registration_count: regs.len(),
        })
        .collect();
    let head = ydbx_peers {
        items: start(&items),
        count: items.len(),
    };
    Owned::new(head, a, (items, parts, paths, regs)).give()
}
