//! `libydbx`: the C ABI of a hub peer (docs/ffi-design.md). The C header
//! `include/ydbx.h` says how each function is used.
//!
//! The contract of each `unsafe` function is the one of the header: a pointer is null or
//! points to what the header names, and a string ends with a zero byte.
// `Fail` is large, but only a failure makes one
#![allow(clippy::result_large_err)]
#![allow(clippy::missing_safety_doc, non_camel_case_types)]

mod abi;
mod owned;
mod serve;

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::os::fd::RawFd;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::Duration;

use ydb::{
    Edit, EditOp, EditOptions, Error, Handle, Incoming, IncomingCall, OnLost, Peer, PeerOptions,
    Registration, Request,
};

pub use abi::*;
use owned::{Arena, Owned};
use serve::{Callback, Routes};

/// A failure before it becomes a `ydbx_error`.
struct Fail {
    status: ydbx_status,
    code: Option<String>,
    message: String,
    tag: Option<String>,
    app_tag: Option<String>,
    path: Option<String>,
}

fn fail(status: ydbx_status, message: impl Into<String>) -> Fail {
    Fail {
        status,
        code: None,
        message: message.into(),
        tag: None,
        app_tag: None,
        path: None,
    }
}

fn invalid(message: impl Into<String>) -> Fail {
    fail(ydbx_status::YDBX_INVALID, message)
}

impl From<Error> for Fail {
    fn from(e: Error) -> Fail {
        use ydbx_status::*;
        let status = match &e {
            Error::Remote { .. } => YDBX_REMOTE,
            Error::Timeout => YDBX_TIMEOUT,
            Error::QueueFull(_) => YDBX_QUEUE_FULL,
            // a message that is too large for the connection
            Error::Io(io) if io.kind() == std::io::ErrorKind::InvalidInput => YDBX_INVALID,
            Error::Io(_) | Error::NotConnected(_) => YDBX_NOT_CONNECTED,
            Error::Yaml(_)
            | Error::InvalidValue(_)
            | Error::InvalidPath(_)
            | Error::InvalidAddress(_) => YDBX_INVALID,
            _ => YDBX_FAILED,
        };
        let mut f = fail(status, e.to_string());
        if let Error::Remote {
            code,
            message,
            detail,
        } = e
        {
            f.code = Some(code);
            f.message = message;
            if let Some(d) = detail {
                f.tag = d.error_tag;
                f.app_tag = d.error_app_tag;
                f.path = d.error_path;
            }
        }
        f
    }
}

thread_local! {
    static LAST: RefCell<Option<Owned<ydbx_error, ()>>> = const { RefCell::new(None) };
}

impl Fail {
    /// The C struct, with its strings in `a`.
    fn to_c(&self, a: &mut Arena) -> ydbx_error {
        ydbx_error {
            status: self.status,
            code: a.opt(self.code.as_deref()),
            message: a.text(&self.message),
            error_tag: a.opt(self.tag.as_deref()),
            error_app_tag: a.opt(self.app_tag.as_deref()),
            error_path: a.opt(self.path.as_deref()),
        }
    }
}

fn record(f: Fail) -> ydbx_status {
    let mut a = Arena::default();
    let head = f.to_c(&mut a);
    let status = head.status;
    LAST.with(|l| *l.borrow_mut() = Some(Owned::new(head, a, ())));
    status
}

/// Run the body of a function: no panic goes to the caller.
fn guard(body: impl FnOnce() -> Result<(), Fail>) -> ydbx_status {
    LAST.with(|l| *l.borrow_mut() = None);
    match catch_unwind(AssertUnwindSafe(body)) {
        Ok(Ok(())) => ydbx_status::YDBX_OK,
        Ok(Err(f)) => record(f),
        Err(panic) => {
            let text = panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "a panic".into());
            record(fail(ydbx_status::YDBX_PANIC, text))
        }
    }
}

/// A connection, as C sees it.
pub struct ydbx_peer {
    peer: Peer,
    /// A panic left the peer in a state that nothing knows.
    broken: bool,
    id: CString,
    hub_id: CString,
    /// The ids of the connections before this one. A pointer to an id is valid until
    /// `ydbx_close`.
    old: Vec<CString>,
    /// Which function gets an event (docs/callback-design.md).
    routes: Routes,
    /// `ydbx_serve` calls a callback now.
    in_callback: bool,
    /// `ydbx_close` was called in a callback. The peer closes when `ydbx_serve` returns.
    closing: bool,
}

/// Run a function on a peer.
unsafe fn with(
    peer: *mut ydbx_peer,
    body: impl FnOnce(&mut Peer) -> Result<(), Fail>,
) -> ydbx_status {
    with_handle(peer, |h| body(&mut h.peer))
}

/// Run a blocking function on a peer: one that sends a request to the hub and waits for the
/// reply. A callback cannot call it (docs/callback-design.md).
unsafe fn blocking(
    peer: *mut ydbx_peer,
    name: &str,
    body: impl FnOnce(&mut Peer) -> Result<(), Fail>,
) -> ydbx_status {
    if peer.as_ref().is_some_and(|h| h.in_callback) {
        return guard(|| {
            Err(fail(
                ydbx_status::YDBX_IN_CALLBACK,
                format!("{name} waits for the hub, so a callback cannot call it. Use ydbx_start"),
            ))
        });
    }
    with(peer, body)
}

/// Run a function on a peer and its C state.
unsafe fn with_handle(
    peer: *mut ydbx_peer,
    body: impl FnOnce(&mut ydbx_peer) -> Result<(), Fail>,
) -> ydbx_status {
    let Some(p) = peer.as_mut() else {
        return guard(|| Err(invalid("the peer is NULL")));
    };
    if p.broken {
        return record(fail(
            ydbx_status::YDBX_PANIC,
            "the peer is not usable after a panic",
        ));
    }
    let status = guard(|| body(p));
    p.broken = status == ydbx_status::YDBX_PANIC;
    // the peer connected again
    if !p.broken && p.id.to_bytes() != p.peer.id().as_bytes() {
        let id = std::mem::replace(&mut p.id, c_string(p.peer.id()));
        let hub_id = std::mem::replace(&mut p.hub_id, c_string(p.peer.hub_id()));
        p.old.extend([id, hub_id]);
    }
    status
}

unsafe fn text<'a>(p: *const c_char, name: &str) -> Result<&'a str, Fail> {
    if p.is_null() {
        return Err(invalid(format!("`{name}` is NULL")));
    }
    CStr::from_ptr(p)
        .to_str()
        .map_err(|_| invalid(format!("`{name}` is not UTF-8")))
}

unsafe fn optional<'a>(p: *const c_char, name: &str) -> Result<Option<&'a str>, Fail> {
    (!p.is_null()).then(|| text(p, name)).transpose()
}

/// The out pointer of a function, set to `empty` until there is a result.
unsafe fn out<'a, T>(p: *mut T, empty: T) -> Result<&'a mut T, Fail> {
    let slot = p
        .as_mut()
        .ok_or_else(|| invalid("the out pointer is NULL"))?;
    *slot = empty;
    Ok(slot)
}

fn c_string(s: &str) -> CString {
    // text of the hub has no zero byte; a name with one shows the replacement character
    CString::new(s.replace('\0', "\u{fffd}")).expect("no zero byte")
}

#[no_mangle]
pub extern "C" fn ydbx_abi_version() -> u32 {
    YDBX_ABI_VERSION
}

#[no_mangle]
pub extern "C" fn ydbx_last_error() -> *const ydbx_error {
    LAST.with(|l| {
        l.borrow()
            .as_ref()
            .map_or(std::ptr::null(), |e| e.head() as *const _)
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_options_init(opts: *mut ydbx_options, name: *const c_char) {
    if let Some(o) = opts.as_mut() {
        *o = ydbx_options {
            name,
            lease_ms: 0,
            connect_timeout_ms: 0,
            max_frame: 0,
            reconnect: 0,
            send_queue: 0,
        };
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_connect(
    addr: *const c_char,
    opts: *const ydbx_options,
    peer: *mut *mut ydbx_peer,
) -> ydbx_status {
    guard(|| {
        let slot = out(peer, std::ptr::null_mut())?;
        let addr = text(addr, "addr")?;
        let mut o = PeerOptions::new("ydbx");
        if let Some(c) = opts.as_ref() {
            o.name = text(c.name, "name")?.to_owned();
            o.lease_ms = (c.lease_ms != 0).then_some(c.lease_ms);
            if c.connect_timeout_ms != 0 {
                o.connect_timeout = Duration::from_millis(c.connect_timeout_ms.into());
            }
            if c.max_frame != 0 {
                o.max_frame = c.max_frame;
            }
            o.reconnect = c.reconnect != 0;
            if c.send_queue != 0 {
                o.send_queue = c.send_queue;
            }
        }
        let p = Peer::connect(addr, o)?;
        *slot = Box::into_raw(Box::new(ydbx_peer {
            id: c_string(p.id()),
            hub_id: c_string(p.hub_id()),
            peer: p,
            broken: false,
            old: Vec::new(),
            routes: Routes::default(),
            in_callback: false,
            closing: false,
        }));
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_close(peer: *mut ydbx_peer) {
    if let Some(h) = peer.as_mut().filter(|h| h.in_callback) {
        h.closing = true;
        return;
    }
    if !peer.is_null() {
        let p = Box::from_raw(peer);
        let _ = catch_unwind(AssertUnwindSafe(|| drop(p)));
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_connected(peer: *const ydbx_peer) -> c_int {
    peer.as_ref()
        .map_or(0, |p| c_int::from(!p.broken && p.peer.connected()))
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_id(peer: *const ydbx_peer) -> *const c_char {
    peer.as_ref().map_or(std::ptr::null(), |p| p.id.as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_hub_id(peer: *const ydbx_peer) -> *const c_char {
    peer.as_ref()
        .map_or(std::ptr::null(), |p| p.hub_id.as_ptr())
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_lease_ms(peer: *const ydbx_peer) -> u64 {
    peer.as_ref()
        .map_or(0, |p| p.peer.lease().as_millis() as u64)
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_fd(peer: *const ydbx_peer) -> RawFd {
    peer.as_ref().map_or(-1, |p| p.peer.fd())
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_get_datastores(
    peer: *mut ydbx_peer,
    list: *mut *mut ydbx_datastores,
) -> ydbx_status {
    with(peer, |p| {
        let slot = out(list, std::ptr::null_mut())?;
        *slot = owned::datastores(p.datastores());
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_datastores_free(list: *mut ydbx_datastores) {
    owned::free::<_, Vec<ydbx_datastore>>(list)
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_list_peers(
    peer: *mut ydbx_peer,
    name: *const c_char,
    list: *mut *mut ydbx_peers,
) -> ydbx_status {
    blocking(peer, "ydbx_list_peers", |p| {
        let slot = out(list, std::ptr::null_mut())?;
        *slot = owned::peers(&p.list_peers(optional(name, "name")?)?);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_peers_free(list: *mut ydbx_peers) {
    owned::free::<_, owned::PeerItems>(list)
}

/// The registration of the program, as the library uses it.
unsafe fn registration_of(r: *const ydbx_registration) -> Result<Registration, Fail> {
    let r = r
        .as_ref()
        .ok_or_else(|| invalid("the registration is NULL"))?;
    let roles = YDBX_ROLE_SUBSCRIBER | YDBX_ROLE_OWNER;
    if r.roles == 0 || r.roles & !roles != 0 {
        return Err(invalid(format!(
            "`roles` is YDBX_ROLE_SUBSCRIBER, YDBX_ROLE_OWNER or the two, not {}",
            r.roles
        )));
    }
    let known = YDBX_HANDLE_CALL | YDBX_HANDLE_CHECK;
    if r.handles & !known != 0 {
        return Err(invalid(format!("unknown `handles` {}", r.handles)));
    }
    if r.flags & !(YDBX_REG_NO_LOCAL | YDBX_REG_NO_INITIAL) != 0 {
        return Err(invalid(format!("unknown `flags` {}", r.flags)));
    }
    let mut handles = Vec::new();
    handles.extend((r.handles & YDBX_HANDLE_CALL != 0).then_some(Handle::Call));
    handles.extend((r.handles & YDBX_HANDLE_CHECK != 0).then_some(Handle::Check));
    let on_lost = match optional(r.on_lost, "on_lost")? {
        Some(name) => name.parse::<OnLost>()?,
        None => OnLost::Stale,
    };
    let mut more_paths = Vec::new();
    if r.more_path_count > 0 {
        if r.more_paths.is_null() {
            return Err(invalid(
                "`more_paths` is NULL and `more_path_count` is not 0",
            ));
        }
        for p in std::slice::from_raw_parts(r.more_paths, r.more_path_count) {
            more_paths.push(text(*p, "more_paths")?.to_owned());
        }
    }
    let subscriber = r.roles & YDBX_ROLE_SUBSCRIBER != 0;
    Ok(Registration {
        subscriber,
        owner: r.roles & YDBX_ROLE_OWNER != 0,
        handles,
        more_paths,
        priority: r.priority,
        on_lost,
        refresh: (r.refresh_ms > 0).then(|| Duration::from_millis(r.refresh_ms)),
        initial: r.flags & YDBX_REG_NO_INITIAL == 0,
        local: r.flags & YDBX_REG_NO_LOCAL == 0,
        group: optional(r.group, "group")?.map(str::to_owned),
        ..Registration::default()
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_register(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    path: *const c_char,
    registration: *const ydbx_registration,
    reg: *mut u64,
) -> ydbx_status {
    blocking(peer, "ydbx_register", |p| {
        let slot = out(reg, 0)?;
        let r = registration_of(registration)?;
        *slot = p.register(text(datastore, "datastore")?, text(path, "path")?, r)?;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_unregister(peer: *mut ydbx_peer, reg: u64) -> ydbx_status {
    if peer.as_ref().is_some_and(|h| h.in_callback) {
        return blocking(peer, "ydbx_unregister", |_| Ok(()));
    }
    with_handle(peer, |h| {
        h.peer.unregister(reg)?;
        h.routes.forget(reg);
        Ok(())
    })
}

/// A function with a datastore and a path.
macro_rules! on_path {
    ($name:ident, $method:ident) => {
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            peer: *mut ydbx_peer,
            datastore: *const c_char,
            path: *const c_char,
        ) -> ydbx_status {
            blocking(peer, stringify!($name), |p| {
                p.$method(text(datastore, "datastore")?, text(path, "path")?)?;
                Ok(())
            })
        }
    };
}

/// A function with a datastore only.
macro_rules! on_datastore {
    ($name:ident, $method:ident) => {
        #[no_mangle]
        pub unsafe extern "C" fn $name(
            peer: *mut ydbx_peer,
            datastore: *const c_char,
        ) -> ydbx_status {
            blocking(peer, stringify!($name), |p| {
                p.$method(text(datastore, "datastore")?)?;
                Ok(())
            })
        }
    };
}

on_path!(ydbx_delete, delete);
on_path!(ydbx_remove, remove);
on_datastore!(ydbx_lock, lock);
on_datastore!(ydbx_unlock, unlock);
on_datastore!(ydbx_commit, commit);
on_datastore!(ydbx_discard, discard);
on_datastore!(ydbx_validate, validate);

#[no_mangle]
pub unsafe extern "C" fn ydbx_merge(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    path: *const c_char,
    yaml: *const c_char,
    flags: c_uint,
) -> ydbx_status {
    blocking(peer, "ydbx_merge", |p| {
        p.merge(
            text(datastore, "datastore")?,
            text(path, "path")?,
            text(yaml, "yaml")?,
            flags & YDBX_IGNORE_NOT_OWNER != 0,
        )?;
        Ok(())
    })
}

unsafe fn edit_of(c: &ydbx_edit_entry) -> Result<Edit, Fail> {
    let op = match c.op {
        0 => EditOp::Merge,
        1 => EditOp::Replace,
        2 => EditOp::Create,
        3 => EditOp::Delete,
        4 => EditOp::Remove,
        5 => EditOp::None,
        o => return Err(invalid(format!("unknown edit operation {o}"))),
    };
    let path = text(c.path, "path")?;
    let mut e = Edit::delete(path);
    e.op = op;
    e.yaml = optional(c.yaml, "yaml")?.map(str::to_owned);
    Ok(e)
}

/// The edits of a request.
unsafe fn edits_of(entries: *const ydbx_edit_entry, count: usize) -> Result<Vec<Edit>, Fail> {
    if entries.is_null() && count != 0 {
        return Err(invalid("`edits` is NULL"));
    }
    let entries = if count == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(entries, count)
    };
    entries.iter().map(|c| edit_of(c)).collect()
}

/// The time that the owners have for a change. 0 is the time of the hub.
fn limit(timeout_ms: u64) -> Option<Duration> {
    (timeout_ms > 0).then(|| Duration::from_millis(timeout_ms))
}

unsafe fn request_of(r: &ydbx_request) -> Result<Request, Fail> {
    use ydbx_request_kind::*;
    const KINDS: [ydbx_request_kind; 12] = [
        YDBX_REQ_REGISTER,
        YDBX_REQ_UNREGISTER,
        YDBX_REQ_LOCK,
        YDBX_REQ_UNLOCK,
        YDBX_REQ_COMMIT,
        YDBX_REQ_DISCARD,
        YDBX_REQ_VALIDATE,
        YDBX_REQ_EDIT,
        YDBX_REQ_EVENT,
        YDBX_REQ_GET,
        YDBX_REQ_CALL,
        YDBX_REQ_LIST_PEERS,
    ];
    let kind = *usize::try_from(r.kind)
        .ok()
        .and_then(|i| KINDS.get(i))
        .ok_or_else(|| invalid(format!("unknown request kind {}", r.kind)))?;
    let datastore = || text(r.datastore, "datastore").map(str::to_owned);
    let path = || text(r.path, "path").map(str::to_owned);
    Ok(match kind {
        YDBX_REQ_REGISTER => Request::Register {
            datastore: datastore()?,
            path: path()?,
            registration: registration_of(r.registration)?,
        },
        YDBX_REQ_UNREGISTER => Request::Unregister { reg: r.reg },
        YDBX_REQ_LOCK => Request::Lock {
            datastore: datastore()?,
        },
        YDBX_REQ_UNLOCK => Request::Unlock {
            datastore: datastore()?,
        },
        YDBX_REQ_COMMIT => Request::Commit {
            datastore: datastore()?,
            timeout: limit(r.timeout_ms),
        },
        YDBX_REQ_DISCARD => Request::Discard {
            datastore: datastore()?,
        },
        YDBX_REQ_VALIDATE => Request::Validate {
            datastore: datastore()?,
        },
        YDBX_REQ_EDIT => Request::Edit {
            datastore: datastore()?,
            edits: edits_of(r.edits, r.edit_count)?,
            ignore: r.flags & YDBX_IGNORE_NOT_OWNER != 0,
            if_version: optional(r.if_version, "if_version")?.map(str::to_owned),
            before: false,
            timeout: limit(r.timeout_ms),
        },
        YDBX_REQ_EVENT => Request::Event {
            datastore: datastore()?,
            path: path()?,
            yaml: text(r.yaml, "yaml")?.to_owned(),
        },
        YDBX_REQ_GET => Request::Get {
            datastore: datastore()?,
            path: path()?,
            timeout: (r.timeout_ms > 0).then(|| Duration::from_millis(r.timeout_ms)),
            content: ydb::Nodes::All,
            metadata: false,
        },
        YDBX_REQ_CALL => Request::Call {
            datastore: datastore()?,
            path: path()?,
            yaml: optional(r.yaml, "yaml")?.map(str::to_owned),
            timeout: Duration::from_millis(r.timeout_ms),
        },
        YDBX_REQ_LIST_PEERS => Request::ListPeers {
            name: optional(r.name, "name")?.map(str::to_owned),
        },
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_request_init(r: *mut ydbx_request, kind: c_int) {
    if let Some(r) = r.as_mut() {
        *r = ydbx_request {
            kind,
            datastore: std::ptr::null(),
            path: std::ptr::null(),
            yaml: std::ptr::null(),
            name: std::ptr::null(),
            registration: std::ptr::null(),
            edits: std::ptr::null(),
            edit_count: 0,
            if_version: std::ptr::null(),
            flags: 0,
            reg: 0,
            // an edit and a commit use the time of the hub
            timeout_ms: match kind {
                k if k == ydbx_request_kind::YDBX_REQ_EDIT as c_int => 0,
                k if k == ydbx_request_kind::YDBX_REQ_COMMIT as c_int => 0,
                _ => 5000,
            },
            callback: None,
            arg: std::ptr::null_mut(),
        };
    }
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_start(
    peer: *mut ydbx_peer,
    request: *const ydbx_request,
    id: *mut u64,
) -> ydbx_status {
    with_handle(peer, |h| {
        let r = request
            .as_ref()
            .ok_or_else(|| invalid("the request is NULL"))?;
        // with a callback, the id comes with each event of the request
        let mut none = 0;
        let slot = match id.as_mut() {
            Some(slot) => {
                *slot = 0;
                slot
            }
            None if r.callback.is_some() => &mut none,
            None => return Err(invalid("`id` is NULL and the request has no callback")),
        };
        let request = request_of(r)?;
        let n = h.peer.start(request.clone())?;
        let callback = r.callback.map(|f| Callback { f, arg: r.arg });
        h.routes.started(n, &request, callback);
        *slot = n;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_cancel(peer: *mut ydbx_peer, id: u64) -> ydbx_status {
    with(peer, |p| {
        p.cancel(id)?;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_edit(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    edits: *const ydbx_edit_entry,
    count: usize,
    if_version: *const c_char,
    flags: c_uint,
) -> ydbx_status {
    ydbx_edit_within(peer, datastore, edits, count, if_version, flags, 0)
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_edit_within(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    edits: *const ydbx_edit_entry,
    count: usize,
    if_version: *const c_char,
    flags: c_uint,
    timeout_ms: u64,
) -> ydbx_status {
    blocking(peer, "ydbx_edit", |p| {
        let datastore = text(datastore, "datastore")?;
        let edits = edits_of(edits, count)?;
        let options = EditOptions {
            ignore: flags & YDBX_IGNORE_NOT_OWNER != 0,
            if_version: optional(if_version, "if_version")?.map(str::to_owned),
            timeout: limit(timeout_ms),
            ..EditOptions::default()
        };
        p.edit_with(datastore, &edits, &options)?;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_commit_within(
    peer: *mut ydbx_peer,
    candidate: *const c_char,
    timeout_ms: u64,
) -> ydbx_status {
    blocking(peer, "ydbx_commit", |p| {
        let candidate = text(candidate, "datastore")?;
        match limit(timeout_ms) {
            Some(t) => p.commit_within(candidate, t)?,
            None => p.commit(candidate)?,
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_get(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    path: *const c_char,
    content: *mut *mut ydbx_content,
) -> ydbx_status {
    blocking(peer, "ydbx_get", |p| {
        let slot = out(content, std::ptr::null_mut())?;
        let c = p.get(text(datastore, "datastore")?, text(path, "path")?)?;
        *slot = owned::content(&c);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_content_free(content: *mut ydbx_content) {
    owned::free::<_, owned::ContentLists>(content)
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_get_within(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    path: *const c_char,
    timeout_ms: u64,
    content: *mut *mut ydbx_content,
) -> ydbx_status {
    blocking(peer, "ydbx_get_within", |p| {
        let slot = out(content, std::ptr::null_mut())?;
        let c = p.get_within(
            text(datastore, "datastore")?,
            text(path, "path")?,
            Duration::from_millis(timeout_ms),
        )?;
        *slot = owned::content(&c);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_event_send(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    path: *const c_char,
    yaml: *const c_char,
) -> ydbx_status {
    blocking(peer, "ydbx_event_send", |p| {
        p.event(
            text(datastore, "datastore")?,
            text(path, "path")?,
            text(yaml, "yaml")?,
        )?;
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_read(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    path: *const c_char,
    content: *mut *mut ydbx_content,
) -> ydbx_status {
    with(peer, |p| {
        let slot = out(content, std::ptr::null_mut())?;
        let c = p.read(text(datastore, "datastore")?, text(path, "path")?)?;
        *slot = owned::content(&c);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_call(
    peer: *mut ydbx_peer,
    datastore: *const c_char,
    path: *const c_char,
    yaml: *const c_char,
    timeout_ms: u64,
    reply: *mut *mut c_char,
) -> ydbx_status {
    blocking(peer, "ydbx_call", |p| {
        let slot = out(reply, std::ptr::null_mut())?;
        let r = p.call(
            text(datastore, "datastore")?,
            text(path, "path")?,
            optional(yaml, "yaml")?,
            Duration::from_millis(timeout_ms),
        )?;
        if let Some(r) = r {
            *slot = c_string(&r).into_raw();
        }
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_string_free(s: *mut c_char) {
    if !s.is_null() {
        drop(CString::from_raw(s));
    }
}

/// The call that `from` and `id` name. An answer uses only these two.
unsafe fn answered(from: *const c_char, id: u64) -> Result<IncomingCall, Fail> {
    Ok(IncomingCall {
        from: text(from, "from")?.to_owned(),
        id,
        reg: 0,
        datastore: String::new(),
        path: String::new(),
        timeout_ms: 0,
        payload: None,
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_respond(
    peer: *mut ydbx_peer,
    from: *const c_char,
    id: u64,
    yaml: *const c_char,
) -> ydbx_status {
    with_handle(peer, |h| {
        let call = answered(from, id)?;
        h.peer.respond(&call, optional(yaml, "yaml")?)?;
        h.routes.answered(&call.from, id);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_change_trees(
    peer: *mut ydbx_peer,
    from: *const c_char,
    id: u64,
    trees: *mut *mut ydbx_trees,
) -> ydbx_status {
    with_handle(peer, |h| {
        let slot = out(trees, std::ptr::null_mut())?;
        let made = h.peer.request_trees(text(from, "from")?, id)?;
        *slot = owned::trees(&made);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_trees_free(trees: *mut ydbx_trees) {
    owned::free::<_, ()>(trees)
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_respond_error(
    peer: *mut ydbx_peer,
    from: *const c_char,
    id: u64,
    code: *const c_char,
    message: *const c_char,
) -> ydbx_status {
    with_handle(peer, |h| {
        let call = answered(from, id)?;
        h.peer
            .respond_error(&call, text(code, "code")?, text(message, "message")?)?;
        h.routes.answered(&call.from, id);
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_poll(
    peer: *mut ydbx_peer,
    timeout_ms: u32,
    events: *mut *mut ydbx_events,
) -> ydbx_status {
    if peer.as_ref().is_some_and(|h| h.in_callback) {
        return guard(|| Err(fail(ydbx_status::YDBX_IN_CALLBACK, IN_CALLBACK)));
    }
    with_handle(peer, |h| {
        let slot = out(events, std::ptr::null_mut())?;
        let mut got = h.peer.poll(Duration::from_millis(timeout_ms.into()))?;
        got.retain(owned::is_shown);
        for e in &got {
            h.routes.route(e);
        }
        *slot = owned::events(&got);
        Ok(())
    })
}

const IN_CALLBACK: &str =
    "a callback cannot call ydbx_serve or ydbx_poll. Return from the callback first";

#[no_mangle]
pub unsafe extern "C" fn ydbx_set_callback(
    peer: *mut ydbx_peer,
    callback: ydbx_callback,
    arg: *mut c_void,
) -> ydbx_status {
    with_handle(peer, |h| {
        h.routes.peer = callback.map(|f| Callback { f, arg });
        Ok(())
    })
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_serve(
    peer: *mut ydbx_peer,
    max: usize,
    served: *mut usize,
) -> ydbx_status {
    if let Some(n) = served.as_mut() {
        *n = 0;
    }
    if peer.as_ref().is_some_and(|h| h.in_callback) {
        return guard(|| Err(fail(ydbx_status::YDBX_IN_CALLBACK, IN_CALLBACK)));
    }
    let mut got = Vec::new();
    let mut routes = Vec::new();
    let status = with_handle(peer, |h| {
        let max = if max == 0 { usize::MAX } else { max };
        got = h.peer.poll_max(Duration::ZERO, max)?;
        // event `k` of `got` is item `k` of the list for C
        got.retain(owned::is_shown);
        routes = got.iter().map(|e| h.routes.route(e)).collect();
        Ok(())
    });
    if status != ydbx_status::YDBX_OK {
        return status;
    }
    let list = owned::events(&got);
    let items = (*list).items;
    let mut n = 0;
    (*peer).in_callback = true;
    for (k, event) in got.iter().enumerate() {
        if (*peer).closing {
            break;
        }
        n += 1;
        match routes[k].or((*peer).routes.peer) {
            Some(c) => (c.f)(peer, items.add(k), c.arg),
            None => {
                // nobody answers it, so the caller does not wait for the time-out
                let (code, m) = ("no_handler", "the peer has no callback for it");
                let _ = with(peer, |p| match event {
                    Incoming::Call(c) => Ok(p.respond_error(c, code, m)?),
                    Incoming::Get(g) => Ok(p.respond_get_error(g, code, m)?),
                    Incoming::Check(c) | Incoming::Apply(c) => {
                        Ok(p.respond_error(&c.request, code, m)?)
                    }
                    _ => Ok(()),
                });
            }
        }
    }
    (*peer).in_callback = false;
    ydbx_events_free(list);
    if (*peer).closing {
        ydbx_close(peer);
    }
    if let Some(s) = served.as_mut() {
        *s = n;
    }
    ydbx_status::YDBX_OK
}

#[no_mangle]
pub unsafe extern "C" fn ydbx_events_free(events: *mut ydbx_events) {
    owned::free::<_, owned::EventItems>(events)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last() -> (ydbx_status, String) {
        let e = unsafe { &*ydbx_last_error() };
        let m = unsafe { CStr::from_ptr(e.message) };
        (e.status, m.to_str().unwrap().to_owned())
    }

    #[test]
    fn a_panic_becomes_a_status() {
        let s = guard(|| panic!("broken {}", 1));
        assert_eq!(s, ydbx_status::YDBX_PANIC);
        assert_eq!(last(), (ydbx_status::YDBX_PANIC, "broken 1".into()));
    }

    #[test]
    fn an_event_that_c_does_not_show_takes_no_place_in_the_list() {
        let ready = Incoming::Ready {
            reg: 1,
            datastore: "running".into(),
            run: "r".into(),
            missing: Vec::new(),
        };
        let loaded = Incoming::OwnerLoaded {
            reg: 1,
            datastore: "running".into(),
            paths: Vec::new(),
            time_ms: 0,
        };
        let mut got = vec![ready, Incoming::Lost, loaded, Incoming::Connected];
        got.retain(owned::is_shown);
        // the callback of event `k` gets item `k`: the two lists have the same places
        assert_eq!(got, vec![Incoming::Lost, Incoming::Connected]);
        let list = owned::events(&got);
        unsafe {
            assert_eq!((*list).count, 2);
            let kinds = [(*(*list).items).kind, (*(*list).items.add(1)).kind];
            assert_eq!(
                kinds,
                [
                    ydbx_event_kind::YDBX_EVENT_LOST,
                    ydbx_event_kind::YDBX_EVENT_CONNECTED
                ]
            );
            ydbx_events_free(list);
        }
    }

    #[test]
    fn an_event_that_c_shows_stays_in_the_list() {
        assert!(owned::is_shown(&Incoming::Lost));
        assert!(owned::is_shown(&Incoming::Synced { reg: 3 }));
    }

    #[test]
    fn a_success_clears_the_last_error() {
        assert_eq!(guard(|| Err(invalid("x"))), ydbx_status::YDBX_INVALID);
        assert_eq!(guard(|| Ok(())), ydbx_status::YDBX_OK);
        assert!(ydbx_last_error().is_null());
    }
}
