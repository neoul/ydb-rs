//! C ABI for the `ydb` crate. Built as `libydb.so` / `libydb.a`; the
//! matching header is `include/ydb.h`.
//!
//! Conventions:
//! * Functions returning `ydb_res` give `YDB_OK` (0) or an error code;
//!   `ydb_last_error()` describes the last error on the calling thread.
//! * Strings returned as `char *` are owned by the caller and must be
//!   released with `ydb_free()`.
//! * A handle may be used from several threads; calls are serialized.
//!   Calling back into the same handle from inside a hook or walk callback
//!   returns `YDB_E_BUSY`.

#![allow(non_camel_case_types, clippy::missing_safety_doc)]

use std::cell::RefCell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ops::ControlFlow;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use ydb_core::{Error, Ydb};

pub type ydb_res = c_int;
pub const YDB_OK: ydb_res = 0;
pub const YDB_E_INVALID_ARGS: ydb_res = 1;
pub const YDB_E_YAML: ydb_res = 2;
pub const YDB_E_PATH: ydb_res = 3;
pub const YDB_E_NOT_FOUND: ydb_res = 4;
pub const YDB_E_TYPE: ydb_res = 5;
pub const YDB_E_IO: ydb_res = 6;
pub const YDB_E_TIMEOUT: ydb_res = 7;
pub const YDB_E_NO_CONN: ydb_res = 8;
pub const YDB_E_CONN: ydb_res = 9;
pub const YDB_E_PROTOCOL: ydb_res = 10;
pub const YDB_E_BUSY: ydb_res = 11;
pub const YDB_E_PANIC: ydb_res = 12;
pub const YDB_E_INVALID: ydb_res = 13;
pub const YDB_E_SCHEMA: ydb_res = 14;
pub const YDB_E_MODULE_NOT_FOUND: ydb_res = 15;
pub const YDB_E_PATH_MISMATCH: ydb_res = 16;

pub const YDB_WALK_LEAF_ONLY: c_int = 1;
pub const YDB_WALK_VALUE_ONLY: c_int = 2;
pub const YDB_WALK_LEAF_FIRST: c_int = 4;

thread_local! {
    static LAST_ERROR: RefCell<CString> = RefCell::new(CString::default());
    static THREAD_ID: u64 = {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        NEXT.fetch_add(1, Ordering::Relaxed)
    };
}

fn set_error(msg: impl Into<String>) {
    let s = msg.into().replace('\0', " ");
    LAST_ERROR.with(|e| *e.borrow_mut() = CString::new(s).unwrap_or_default());
}

fn clear_error() {
    LAST_ERROR.with(|e| *e.borrow_mut() = CString::default());
}

fn code(e: &Error) -> ydb_res {
    match e {
        Error::Yaml(_) => YDB_E_YAML,
        Error::Schema { .. } => YDB_E_SCHEMA,
        Error::ModuleNotFound { .. } => YDB_E_MODULE_NOT_FOUND,
        Error::PathMismatch(_) => YDB_E_PATH_MISMATCH,
        Error::InvalidPath(_) => YDB_E_PATH,
        Error::NotFound(_) => YDB_E_NOT_FOUND,
        Error::Deserialize(_) | Error::Serialize(_) => YDB_E_TYPE,
        Error::InvalidAddress(_) | Error::InvalidFlags(_) => YDB_E_INVALID_ARGS,
        Error::NotConnected(_) => YDB_E_NO_CONN,
        Error::AlreadyConnected(_) => YDB_E_CONN,
        Error::Timeout => YDB_E_TIMEOUT,
        Error::Protocol(_) => YDB_E_PROTOCOL,
        Error::Validation(_) => YDB_E_INVALID,
        Error::Io(_) => YDB_E_IO,
        _ => YDB_E_INVALID_ARGS,
    }
}

/// Opaque handle (`ydb_t *` in C).
pub struct ydb_t {
    inner: Mutex<Ydb>,
    owner: AtomicU64,
    id: Mutex<CString>,
}

struct Fail(ydb_res);

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        set_error(e.to_string());
        Fail(code(&e))
    }
}

fn invalid(msg: &str) -> Fail {
    set_error(msg);
    Fail(YDB_E_INVALID_ARGS)
}

/// Run `f` with exclusive access to the instance, catching panics.
unsafe fn with_db<R>(
    db: *mut ydb_t,
    f: impl FnOnce(&mut Ydb) -> Result<R, Fail>,
) -> Result<R, Fail> {
    let Some(h) = db.as_ref() else {
        return Err(invalid("null ydb handle"));
    };
    let me = THREAD_ID.with(|t| *t);
    if h.owner.load(Ordering::Acquire) == me {
        set_error("re-entrant call on the same ydb handle (from a hook or walk callback)");
        return Err(Fail(YDB_E_BUSY));
    }
    let mut guard = h.inner.lock().unwrap_or_else(|p| p.into_inner());
    h.owner.store(me, Ordering::Release);
    let r = catch_unwind(AssertUnwindSafe(|| f(&mut guard)));
    h.owner.store(0, Ordering::Release);
    match r {
        Ok(r) => r,
        Err(p) => {
            let msg = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "panic".into());
            set_error(format!("internal panic: {msg}"));
            Err(Fail(YDB_E_PANIC))
        }
    }
}

unsafe fn s<'a>(p: *const c_char, what: &str) -> Result<&'a str, Fail> {
    if p.is_null() {
        return Err(invalid(&format!("{what} is NULL")));
    }
    CStr::from_ptr(p)
        .to_str()
        .map_err(|_| invalid(&format!("{what} is not valid UTF-8")))
}

unsafe fn opt_s(p: *const c_char, default: &str) -> Result<&str, Fail> {
    if p.is_null() {
        Ok(default)
    } else {
        s(p, "string")
    }
}

fn res(r: Result<(), Fail>) -> ydb_res {
    match r {
        Ok(()) => {
            clear_error();
            YDB_OK
        }
        Err(Fail(c)) => c,
    }
}

fn out_str(r: Result<Option<String>, Fail>) -> *mut c_char {
    match r {
        Ok(Some(v)) => {
            clear_error();
            CString::new(v.replace('\0', "")).map_or(ptr::null_mut(), CString::into_raw)
        }
        Ok(None) => ptr::null_mut(),
        Err(_) => ptr::null_mut(),
    }
}

fn cstring(v: &str) -> CString {
    CString::new(v.replace('\0', "")).unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Lifecycle
// ---------------------------------------------------------------------------

/// Library version string (static).
#[no_mangle]
pub extern "C" fn ydb_version() -> *const c_char {
    concat!(env!("CARGO_PKG_VERSION"), "\0").as_ptr().cast()
}

/// Description of the last error on this thread ("" if none). Valid until
/// the next ydb call on this thread.
#[no_mangle]
pub extern "C" fn ydb_last_error() -> *const c_char {
    LAST_ERROR.with(|e| e.borrow().as_ptr())
}

/// Create an instance. Returns NULL if `name` is NULL or not UTF-8.
#[no_mangle]
pub unsafe extern "C" fn ydb_open(name: *const c_char) -> *mut ydb_t {
    let Ok(name) = s(name, "name") else {
        return ptr::null_mut();
    };
    let db = Ydb::new(name);
    let id = cstring(db.id());
    Box::into_raw(Box::new(ydb_t {
        inner: Mutex::new(db),
        owner: AtomicU64::new(0),
        id: Mutex::new(id),
    }))
}

/// Destroy an instance (closes its channels). NULL is ignored.
#[no_mangle]
pub unsafe extern "C" fn ydb_close(db: *mut ydb_t) {
    if !db.is_null() {
        let h = Box::from_raw(db);
        let _ = catch_unwind(AssertUnwindSafe(move || drop(h)));
    }
}

/// Instance id (`name.pid`). Valid until `ydb_close` or `ydb_set_id`.
#[no_mangle]
pub unsafe extern "C" fn ydb_id(db: *mut ydb_t) -> *const c_char {
    match db.as_ref() {
        Some(h) => h.id.lock().unwrap_or_else(|p| p.into_inner()).as_ptr(),
        None => c"".as_ptr(),
    }
}

/// Override the instance id (unique among connected instances).
#[no_mangle]
pub unsafe extern "C" fn ydb_set_id(db: *mut ydb_t, id: *const c_char) -> ydb_res {
    let r = with_db(db, |d| {
        let id = s(id, "id")?;
        d.set_id(id);
        Ok(cstring(id))
    });
    match r {
        Ok(c) => {
            if let Some(h) = db.as_ref() {
                *h.id.lock().unwrap_or_else(|p| p.into_inner()) = c;
            }
            clear_error();
            YDB_OK
        }
        Err(Fail(c)) => c,
    }
}

/// Free a string returned by this library.
#[no_mangle]
pub unsafe extern "C" fn ydb_free(p: *mut c_char) {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Merge YAML into the tree.
#[no_mangle]
pub unsafe extern "C" fn ydb_write(db: *mut ydb_t, yaml: *const c_char) -> ydb_res {
    res(with_db(db, |d| Ok(d.write(s(yaml, "yaml")?)?)))
}

/// Delete what the YAML describes.
#[no_mangle]
pub unsafe extern "C" fn ydb_delete(db: *mut ydb_t, yaml: *const c_char) -> ydb_res {
    res(with_db(db, |d| Ok(d.delete(s(yaml, "yaml")?)?)))
}

/// Merge a YAML file.
#[no_mangle]
pub unsafe extern "C" fn ydb_load(db: *mut ydb_t, file: *const c_char) -> ydb_res {
    res(with_db(db, |d| Ok(d.load(s(file, "file")?)?)))
}

unsafe fn put_count(out: *mut usize, n: usize) {
    if !out.is_null() {
        *out = n;
    }
}

/// Assignment: `/path=value` or `.path = "value"`. `count` (nullable)
/// receives the number of nodes written.
#[no_mangle]
pub unsafe extern "C" fn ydb_path_write(
    db: *mut ydb_t,
    assignment: *const c_char,
    count: *mut usize,
) -> ydb_res {
    res(with_db(db, |d| {
        let n = d.write_path(s(assignment, "assignment")?)?;
        put_count(count, n);
        Ok(())
    }))
}

/// Set the scalar at `path` (slash or yq). `count` is nullable.
#[no_mangle]
pub unsafe extern "C" fn ydb_set(
    db: *mut ydb_t,
    path: *const c_char,
    value: *const c_char,
    count: *mut usize,
) -> ydb_res {
    res(with_db(db, |d| {
        let n = d.set(s(path, "path")?, opt_s(value, "")?)?;
        put_count(count, n);
        Ok(())
    }))
}

/// Merge a YAML document at `path`.
#[no_mangle]
pub unsafe extern "C" fn ydb_write_at(
    db: *mut ydb_t,
    path: *const c_char,
    yaml: *const c_char,
) -> ydb_res {
    res(with_db(db, |d| {
        d.write_at(s(path, "path")?, s(yaml, "yaml")?)?;
        Ok(())
    }))
}

/// Merge a JSON document at `path` (numbers and booleans become text).
#[no_mangle]
pub unsafe extern "C" fn ydb_write_json(
    db: *mut ydb_t,
    path: *const c_char,
    json: *const c_char,
) -> ydb_res {
    res(with_db(db, |d| {
        let j: serde_json::Value = serde_json::from_str(s(json, "json")?)
            .map_err(|e| invalid(&format!("invalid JSON: {e}")))?;
        d.put(s(path, "path")?, ydb_core::Node::from_json(&j))?;
        Ok(())
    }))
}

/// Declare a YANG list at `path`. `keys` lists the key leaves in `key`
/// statement order, separated by spaces, commas or semicolons
/// ("name" or "prefix next-hop").
#[no_mangle]
pub unsafe extern "C" fn ydb_define_list(
    db: *mut ydb_t,
    path: *const c_char,
    keys: *const c_char,
    user_ordered: c_int,
) -> ydb_res {
    res(with_db(db, |d| {
        let keys: Vec<&str> = s(keys, "keys")?
            .split([' ', ',', ';'])
            .filter(|k| !k.is_empty())
            .collect();
        d.define_list(s(path, "path")?, &keys, user_ordered != 0)?;
        Ok(())
    }))
}

/// Declare a YANG leaf-list at `path` (values are kept unique).
#[no_mangle]
pub unsafe extern "C" fn ydb_define_leaf_list(
    db: *mut ydb_t,
    path: *const c_char,
    user_ordered: c_int,
) -> ydb_res {
    res(with_db(db, |d| {
        d.define_leaf_list(s(path, "path")?, user_ordered != 0)?;
        Ok(())
    }))
}

/// Load a `.yang` module (and its imports/includes). Writes are checked
/// against the loaded modules from now on.
#[no_mangle]
pub unsafe extern "C" fn ydb_load_yang(db: *mut ydb_t, file: *const c_char) -> ydb_res {
    res(with_db(db, |d| {
        d.load_yang(s(file, "file")?)?;
        Ok(())
    }))
}

/// Add a directory to search for imported YANG modules.
#[no_mangle]
pub unsafe extern "C" fn ydb_add_yang_path(db: *mut ydb_t, dir: *const c_char) -> ydb_res {
    res(with_db(db, |d| {
        d.add_yang_path(s(dir, "dir")?);
        Ok(())
    }))
}

/// Strict (1, default): reject data the modules do not define. Lenient (0): keep it.
#[no_mangle]
pub unsafe extern "C" fn ydb_set_strict(db: *mut ydb_t, strict: c_int) -> ydb_res {
    res(with_db(db, |d| {
        d.set_strict(strict != 0);
        Ok(())
    }))
}

/// Strict (0, default): loading a module with an unresolved reference fails with
/// `YDB_E_SCHEMA`. Lenient (1): it loads and the problem is only a warning.
#[no_mangle]
pub unsafe extern "C" fn ydb_set_lenient_schema(db: *mut ydb_t, lenient: c_int) -> ydb_res {
    res(with_db(db, |d| {
        d.set_lenient_schema(lenient != 0);
        Ok(())
    }))
}

/// Check the whole tree against the modules. JSON array of
/// `{"path": ..., "message": ...}` ("[]" when valid).
#[no_mangle]
pub unsafe extern "C" fn ydb_validate(db: *mut ydb_t) -> *mut c_char {
    out_str(with_db(db, |d| {
        let v: Vec<serde_json::Value> = d
            .validate()
            .into_iter()
            .map(|i| serde_json::json!({ "path": i.path.to_string(), "message": i.message }))
            .collect();
        Ok(Some(serde_json::Value::Array(v).to_string()))
    }))
}

/// pyang-style tree of the loaded modules, or NULL without modules.
#[no_mangle]
pub unsafe extern "C" fn ydb_schema_tree(db: *mut ydb_t) -> *mut c_char {
    out_str(with_db(db, |d| Ok(d.schema().map(|s| s.tree()))))
}

/// Delete node(s) at `path`. `count` (nullable) receives how many existed.
#[no_mangle]
pub unsafe extern "C" fn ydb_remove(
    db: *mut ydb_t,
    path: *const c_char,
    count: *mut usize,
) -> ydb_res {
    res(with_db(db, |d| {
        let n = d.remove(s(path, "path")?)?;
        put_count(count, n);
        Ok(())
    }))
}

/// Remove everything.
#[no_mangle]
pub unsafe extern "C" fn ydb_clear(db: *mut ydb_t) -> ydb_res {
    res(with_db(db, |d| {
        d.clear();
        Ok(())
    }))
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

/// The scalar at `path` (or its YANG default), or NULL if missing or not a scalar.
#[no_mangle]
pub unsafe extern "C" fn ydb_get(db: *mut ydb_t, path: *const c_char) -> *mut c_char {
    out_str(with_db(db, |d| {
        let p = s(path, "path")?;
        if let Some(v) = d.get(p) {
            return Ok(Some(v));
        }
        set_error(match d.node(p) {
            Some(_) => format!("{p}: not a scalar"),
            None => format!("{p}: not found"),
        });
        Ok(None)
    }))
}

/// 1 if `path` matches a node, 0 otherwise.
#[no_mangle]
pub unsafe extern "C" fn ydb_exists(db: *mut ydb_t, path: *const c_char) -> c_int {
    with_db(db, |d| Ok(d.node(s(path, "path")?).is_some() as c_int)).unwrap_or(0)
}

/// YAML of the subtree at `path` (NULL or "/" for all), or NULL if missing.
#[no_mangle]
pub unsafe extern "C" fn ydb_dump(db: *mut ydb_t, path: *const c_char) -> *mut c_char {
    out_str(with_db(db, |d| {
        let p = opt_s(path, "/")?;
        let r = d.dump(p);
        if r.is_none() {
            set_error(format!("{p}: not found"));
        }
        Ok(r)
    }))
}

/// JSON of the subtree at `path`, or NULL if missing.
#[no_mangle]
pub unsafe extern "C" fn ydb_get_json(db: *mut ydb_t, path: *const c_char) -> *mut c_char {
    out_str(with_db(db, |d| {
        let p = opt_s(path, "/")?;
        let r = d.to_json(p).map(|j| j.to_string());
        if r.is_none() {
            set_error(format!("{p}: not found"));
        }
        Ok(r)
    }))
}

/// Every match of a yq-style expression as a JSON array of
/// `{"path": ".a[0]", "value": <json>}`. NULL on a malformed expression.
#[no_mangle]
pub unsafe extern "C" fn ydb_query(db: *mut ydb_t, expr: *const c_char) -> *mut c_char {
    out_str(with_db(db, |d| {
        let hits = d.query(s(expr, "expr")?)?;
        let arr: Vec<serde_json::Value> = hits
            .into_iter()
            .map(|(p, n)| serde_json::json!({ "path": p.to_string(), "value": n.to_json() }))
            .collect();
        Ok(Some(serde_json::Value::Array(arr).to_string()))
    }))
}

/// Walk callback: `value` is NULL for containers. Return non-zero to stop.
pub type ydb_walk_cb = Option<
    unsafe extern "C" fn(user: *mut c_void, path: *const c_char, value: *const c_char) -> c_int,
>;

/// Visit every descendant of the node(s) at `path`. `flags` is a mask of
/// `YDB_WALK_*`.
#[no_mangle]
pub unsafe extern "C" fn ydb_walk(
    db: *mut ydb_t,
    path: *const c_char,
    flags: c_int,
    cb: ydb_walk_cb,
    user: *mut c_void,
) -> ydb_res {
    res(with_db(db, |d| {
        let cb = cb.ok_or_else(|| invalid("callback is NULL"))?;
        let opts = ydb_core::WalkOptions {
            leaf_only: flags & YDB_WALK_LEAF_ONLY != 0,
            value_only: flags & YDB_WALK_VALUE_ONLY != 0,
            leaf_first: flags & YDB_WALK_LEAF_FIRST != 0,
        };
        d.walk(opt_s(path, "/")?, opts, |p, n| {
            let cp = cstring(&p.to_string());
            let cv = n.as_str().map(cstring);
            let stop = cb(
                user,
                cp.as_ptr(),
                cv.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
            );
            if stop != 0 {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        })?;
        Ok(())
    }))
}

// ---------------------------------------------------------------------------
// Hooks
// ---------------------------------------------------------------------------

struct UserPtr(*mut c_void);
// SAFETY: the C caller is responsible for the thread-safety of `user`.
unsafe impl Send for UserPtr {}

/// Write hook: `op` is 'c', 'r' or 'd'; `path` is in yq form; `old_value`
/// and `new_value` are NULL for containers or when absent.
pub type ydb_write_hook = Option<
    unsafe extern "C" fn(
        user: *mut c_void,
        op: c_char,
        path: *const c_char,
        old_value: *const c_char,
        new_value: *const c_char,
    ),
>;

/// Call `hook` for every change at or below `path`. Returns a hook id, or 0
/// on error.
#[no_mangle]
pub unsafe extern "C" fn ydb_on_write(
    db: *mut ydb_t,
    path: *const c_char,
    hook: ydb_write_hook,
    user: *mut c_void,
) -> u64 {
    with_db(db, |d| {
        let hook = hook.ok_or_else(|| invalid("hook is NULL"))?;
        let user = UserPtr(user);
        let id = d.on_write(s(path, "path")?, move |_, c| {
            let u = &user;
            let p = cstring(&c.path.to_string());
            let old = c.old_value().map(cstring);
            let new = c.value().map(cstring);
            hook(
                u.0,
                c.op.as_char() as c_char,
                p.as_ptr(),
                old.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
                new.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
            );
        })?;
        clear_error();
        Ok(id)
    })
    .unwrap_or(0)
}

/// Output buffer for read hooks.
pub struct ydb_buf(String);

/// Append YAML text to a read hook's output.
#[no_mangle]
pub unsafe extern "C" fn ydb_buf_write(buf: *mut ydb_buf, text: *const c_char) {
    if let (Some(b), false) = (buf.as_mut(), text.is_null()) {
        b.0.push_str(&CStr::from_ptr(text).to_string_lossy());
    }
}

/// Read hook: write YAML (relative to the hook's path) into `out` with
/// `ydb_buf_write`; it is merged before the read completes. `path` is the
/// path being read.
pub type ydb_read_hook =
    Option<unsafe extern "C" fn(user: *mut c_void, path: *const c_char, out: *mut ydb_buf)>;

/// Call `hook` before data at, above or below `path` is read. Returns a hook
/// id, or 0 on error.
#[no_mangle]
pub unsafe extern "C" fn ydb_on_read(
    db: *mut ydb_t,
    path: *const c_char,
    hook: ydb_read_hook,
    user: *mut c_void,
) -> u64 {
    with_db(db, |d| {
        let hook = hook.ok_or_else(|| invalid("hook is NULL"))?;
        let user = UserPtr(user);
        let id = d.on_read(s(path, "path")?, move |p| {
            let u = &user;
            let cp = cstring(&p.to_string());
            let mut buf = ydb_buf(String::new());
            hook(u.0, cp.as_ptr(), &mut buf);
            (!buf.0.is_empty()).then_some(buf.0)
        })?;
        clear_error();
        Ok(id)
    })
    .unwrap_or(0)
}

/// Unregister a hook.
#[no_mangle]
pub unsafe extern "C" fn ydb_remove_hook(db: *mut ydb_t, id: u64) -> ydb_res {
    res(with_db(db, |d| {
        if d.remove_hook(id) {
            Ok(())
        } else {
            set_error(format!("no hook {id}"));
            Err(Fail(YDB_E_NOT_FOUND))
        }
    }))
}

// ---------------------------------------------------------------------------
// IPC
// ---------------------------------------------------------------------------

/// Open a channel. `flags`: "pub", "sub", "sub:w", "sub:w,s", ...
#[no_mangle]
pub unsafe extern "C" fn ydb_connect(
    db: *mut ydb_t,
    addr: *const c_char,
    flags: *const c_char,
) -> ydb_res {
    res(with_db(db, |d| {
        Ok(d.connect(s(addr, "addr")?, opt_s(flags, "sub")?)?)
    }))
}

/// Close a channel.
#[no_mangle]
pub unsafe extern "C" fn ydb_disconnect(db: *mut ydb_t, addr: *const c_char) -> ydb_res {
    res(with_db(db, |d| Ok(d.disconnect(s(addr, "addr")?)?)))
}

/// 1 if any channel is open.
#[no_mangle]
pub unsafe extern "C" fn ydb_is_connected(db: *mut ydb_t) -> c_int {
    with_db(db, |d| Ok(d.is_connected() as c_int)).unwrap_or(0)
}

/// Process IPC traffic, waiting up to `timeout_ms` (negative: forever).
#[no_mangle]
pub unsafe extern "C" fn ydb_serve(db: *mut ydb_t, timeout_ms: c_int) -> ydb_res {
    let t = (timeout_ms >= 0).then(|| Duration::from_millis(timeout_ms as u64));
    res(with_db(db, |d| {
        d.serve(t)?;
        Ok(())
    }))
}

/// File descriptor that becomes readable when `ydb_serve` has work, or -1.
#[no_mangle]
pub unsafe extern "C" fn ydb_fd(db: *mut ydb_t) -> c_int {
    with_db(db, |d| Ok(d.fd().unwrap_or(-1))).unwrap_or(-1)
}

/// Wait until queued messages are sent.
#[no_mangle]
pub unsafe extern "C" fn ydb_flush(db: *mut ydb_t) -> ydb_res {
    res(with_db(db, |d| Ok(d.flush()?)))
}

/// Ask the publisher to refresh `path` and wait for the result.
#[no_mangle]
pub unsafe extern "C" fn ydb_sync(db: *mut ydb_t, path: *const c_char) -> ydb_res {
    res(with_db(db, |d| Ok(d.sync(opt_s(path, "/")?)?)))
}

/// Timeout for sync and flush, in milliseconds.
#[no_mangle]
pub unsafe extern "C" fn ydb_set_timeout(db: *mut ydb_t, ms: c_int) -> ydb_res {
    res(with_db(db, |d| {
        d.set_timeout(Duration::from_millis(ms.max(0) as u64));
        Ok(())
    }))
}

/// Write in the instance that owns the data at the path.
#[no_mangle]
pub unsafe extern "C" fn ydb_whisper_write(db: *mut ydb_t, assignment: *const c_char) -> ydb_res {
    res(with_db(db, |d| {
        Ok(d.whisper_write(s(assignment, "assignment")?)?)
    }))
}

/// Delete in the instance that owns the data at the path.
#[no_mangle]
pub unsafe extern "C" fn ydb_whisper_delete(db: *mut ydb_t, path: *const c_char) -> ydb_res {
    res(with_db(db, |d| Ok(d.whisper_delete(s(path, "path")?)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_errors_map_to_their_own_codes() {
        let schema = Error::Schema {
            file: "m.yang".into(),
            line: 3,
            msg: "x".into(),
        };
        assert_eq!(code(&schema), YDB_E_SCHEMA);
        let missing = Error::ModuleNotFound {
            name: "m".into(),
            search: "[]".into(),
        };
        assert_eq!(code(&missing), YDB_E_MODULE_NOT_FOUND);
        assert_eq!(code(&Error::PathMismatch("x".into())), YDB_E_PATH_MISMATCH);
        assert_eq!(code(&Error::InvalidPath("x".into())), YDB_E_PATH);
        assert_eq!(code(&Error::Yaml("x".into())), YDB_E_YAML);
        assert_eq!(code(&Error::Validation("x".into())), YDB_E_INVALID);
    }
}
