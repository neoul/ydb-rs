//! The types of `include/ydbx.h`, in the order of the header.

use std::ffi::{c_char, c_int, c_uint, c_void};

pub const YDBX_ABI_VERSION: u32 = 15;
pub const YDBX_IGNORE_NOT_OWNER: u32 = 1;
pub const YDBX_ROLE_SUBSCRIBER: u32 = 1;
pub const YDBX_ROLE_OWNER: u32 = 2;
pub const YDBX_HANDLE_CALL: u32 = 1;
pub const YDBX_HANDLE_REFRESH: u32 = 2;
pub const YDBX_HANDLE_CHECK: u32 = 4;
pub const YDBX_HANDLE_APPLY: u32 = 8;
pub const YDBX_HANDLE_LOAD: u32 = 16;
pub const YDBX_REG_NO_LOCAL: u32 = 2;
pub const YDBX_REG_NO_INITIAL: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ydbx_status {
    YDBX_OK,
    YDBX_REMOTE,
    YDBX_TIMEOUT,
    YDBX_NOT_CONNECTED,
    YDBX_INVALID,
    YDBX_FAILED,
    YDBX_PANIC,
    YDBX_IN_CALLBACK,
    YDBX_QUEUE_FULL,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ydbx_event_kind {
    YDBX_EVENT_CHANGE,
    YDBX_EVENT_EVENT,
    YDBX_EVENT_STALE,
    YDBX_EVENT_SYNCED,
    YDBX_EVENT_CALL,
    YDBX_EVENT_CANCELLED,
    YDBX_EVENT_ERROR,
    YDBX_EVENT_REPLY,
    YDBX_EVENT_LOST,
    YDBX_EVENT_CONNECTED,
    YDBX_EVENT_OWNER,
    YDBX_EVENT_REFRESH,
    YDBX_EVENT_CHECK,
    YDBX_EVENT_APPLY,
    YDBX_EVENT_RESTORE_FAILED,
    YDBX_EVENT_LOAD,
    YDBX_EVENT_LOADED,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ydbx_delta_op {
    YDBX_DELTA_CREATED,
    YDBX_DELTA_MODIFIED,
    YDBX_DELTA_DELETED,
}

#[repr(C)]
pub struct ydbx_delta {
    pub op: ydbx_delta_op,
    pub path: *const c_char,
    pub old_yaml: *const c_char,
    pub new_yaml: *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ydbx_request_kind {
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
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ydbx_answer {
    YDBX_ANSWER_DONE,
    YDBX_ANSWER_CONTENT,
    YDBX_ANSWER_CALL,
    YDBX_ANSWER_PEERS,
}

#[repr(C)]
pub struct ydbx_registration {
    pub roles: u32,
    pub handles: u32,
    pub priority: i64,
    pub on_lost: *const c_char,
    pub flags: u32,
    pub refresh_ms: u64,
    pub more_paths: *const *const c_char,
    pub more_path_count: usize,
    pub group: *const c_char,
}

#[repr(C)]
pub struct ydbx_request {
    pub kind: c_int,
    pub datastore: *const c_char,
    pub path: *const c_char,
    pub yaml: *const c_char,
    pub name: *const c_char,
    pub registration: *const ydbx_registration,
    pub changes: *const ydbx_change,
    pub change_count: usize,
    pub if_version: *const c_char,
    pub flags: c_uint,
    pub reg: u64,
    pub timeout_ms: u64,
    pub callback: ydbx_callback,
    pub arg: *mut c_void,
}

/// A function of the program that `ydbx_serve` calls for an event.
pub type ydbx_callback =
    Option<unsafe extern "C" fn(*mut crate::ydbx_peer, *const ydbx_event, *mut c_void)>;

#[repr(C)]
pub struct ydbx_reply {
    pub status: ydbx_status,
    pub answer: ydbx_answer,
    pub error: *const ydbx_error,
    pub content: *const ydbx_content,
    pub yaml: *const c_char,
    pub peers: *const ydbx_peers,
}

#[repr(C)]
pub struct ydbx_change {
    pub op: c_int,
    pub path: *const c_char,
    pub yaml: *const c_char,
}

#[repr(C)]
pub struct ydbx_options {
    pub name: *const c_char,
    pub lease_ms: u64,
    pub connect_timeout_ms: u32,
    pub max_frame: usize,
    pub reconnect: c_int,
    pub send_queue: usize,
}

#[repr(C)]
pub struct ydbx_error {
    pub status: ydbx_status,
    pub code: *const c_char,
    pub message: *const c_char,
    pub error_tag: *const c_char,
    pub error_app_tag: *const c_char,
    pub error_path: *const c_char,
}

#[repr(C)]
pub struct ydbx_content {
    pub yaml: *const c_char,
    pub stale: *const *const c_char,
    pub stale_count: usize,
    pub version: *const c_char,
    pub unrefreshed: *const *const c_char,
    pub unrefreshed_count: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ydbx_restore_part {
    YDBX_RESTORE_REGISTRATION,
    YDBX_RESTORE_DATA,
}

#[repr(C)]
pub struct ydbx_restore_failure {
    pub part: ydbx_restore_part,
    pub reg: u64,
    pub datastore: *const c_char,
    pub path: *const c_char,
    pub code: *const c_char,
    pub message: *const c_char,
}

#[repr(C)]
pub struct ydbx_event {
    pub kind: ydbx_event_kind,
    pub reg: u64,
    pub id: u64,
    pub timeout_ms: u64,
    pub from: *const c_char,
    pub datastore: *const c_char,
    pub path: *const c_char,
    pub yaml: *const c_char,
    pub code: *const c_char,
    pub message: *const c_char,
    pub reply: *const ydbx_reply,
    pub state: c_int,
    pub more: c_int,
    pub deltas: *const ydbx_delta,
    pub delta_count: usize,
    pub back: c_int,
    pub failures: *const ydbx_restore_failure,
    pub failure_count: usize,
    pub warnings: *const *const c_char,
    pub warning_count: usize,
}

#[repr(C)]
pub struct ydbx_trees {
    pub old_yaml: *const c_char,
    pub new_yaml: *const c_char,
}

#[repr(C)]
pub struct ydbx_events {
    pub items: *const ydbx_event,
    pub count: usize,
}

#[repr(C)]
pub struct ydbx_datastore {
    pub name: *const c_char,
    pub schema: *const c_char,
    pub content: *const c_char,
    pub config_from: *const c_char,
    pub message_defaults: *const c_char,
    pub commit_to: *const c_char,
}

#[repr(C)]
pub struct ydbx_datastores {
    pub items: *const ydbx_datastore,
    pub count: usize,
}

#[repr(C)]
pub struct ydbx_pair {
    pub name: *const c_char,
    pub value: *const c_char,
}

#[repr(C)]
pub struct ydbx_registration_summary {
    pub reg: u64,
    pub datastore: *const c_char,
    pub paths: *const *const c_char,
    pub path_count: usize,
    pub roles: u32,
    pub handles: u32,
    pub priority: i64,
}

#[repr(C)]
pub struct ydbx_peer_summary {
    pub id: *const c_char,
    pub name: *const c_char,
    pub transport: *const c_char,
    pub info: *const ydbx_pair,
    pub info_count: usize,
    pub registrations: *const ydbx_registration_summary,
    pub registration_count: usize,
}

#[repr(C)]
pub struct ydbx_peers {
    pub items: *const ydbx_peer_summary,
    pub count: usize,
}
