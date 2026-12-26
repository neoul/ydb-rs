//! # ydb — YAML DataBlock
//!
//! A Rust rewrite of [libydb](https://github.com/neoul/libydb). `ydb` keeps
//! hierarchical configuration and state data as a tree built from YAML, and
//! lets you:
//!
//! * merge and delete data with YAML ([`Ydb::write`], [`Ydb::delete`]),
//! * address data with slash paths (`/a/b/0`) or yq-style expressions
//!   (`.a.b[0]`, `.list[]`, `..name`, `select(.k == "v")`) — see [`path`],
//! * read and write typed Rust values through serde ([`Ydb::read`],
//!   [`Ydb::write_value`]),
//! * react to changes ([`Ydb::on_write`], [`Ydb::on_write_batch`]) and
//!   produce data on demand ([`Ydb::on_read`]),
//! * share data between processes through a hub ([`HubServer`], [`Peer`]).
//!
//! ```
//! use ydb::Ydb;
//!
//! let mut db = Ydb::new("system");
//! db.write("system:\n  hostname: my-machine\n  fan-speed: 100\n").unwrap();
//! let speed: u32 = db.read(".system.fan-speed").unwrap();
//! assert_eq!(speed, 100);
//!
//! db.set(".system.fan[0].speed", "80").unwrap();      // yq path; creates a sequence
//! db.write_path(".system.fan[+].speed = 90").unwrap(); // append an entry
//! db.set("/system/fan/1/rpm", "4000").unwrap();       // slash path
//! assert_eq!(db.get(".system.fan[-1].speed").as_deref(), Some("90"));
//! assert_eq!(db.get("/system/fan/1/rpm").as_deref(), Some("4000"));
//! ```

#![warn(missing_docs)]

mod change;
mod db;
mod de;
mod emit;
mod error;
pub mod ipc;
mod mount;
mod names;
mod node;
pub mod path;
mod query;
mod rpc_error;
pub mod schema;
mod tree;
pub mod xpath;
mod yaml;
pub mod yang;
mod yangdb;

pub use change::{Change, Op};
pub use db::{HookId, Ydb};
pub use de::{from_node, from_yaml, to_node, to_yaml};
pub use error::{Error, ErrorDetail, ErrorEntry, Layer, Result};
pub use ipc::addr::Address;
pub use ipc::hub::server::{DatastoreSpec, HubOptions, HubServer, OwnerSpec, SchemaSpec};
pub use ipc::message::{Cause, Missing, Modified, NodeMetadata, NodeOwner};
pub use ipc::op::{Nodes, OnLost, OwnerState};
pub use ipc::peer::{
    Answer, ChangeTrees, Content, DatastoreInfo, Delta, DeltaOp, EditOptions, Handle, Incoming,
    IncomingCall, IncomingChange, IncomingGet, Library, LibraryDatastore, LibraryModule,
    LibrarySchema, ModuleText, Peer, PeerOptions, PeerSummary, Registration, RegistrationSummary,
    ReplyError, Request, RestoreFailure,
};
pub use ipc::session::OwnerEdit;
pub use ipc::storage::Storage;
pub use names::Names;
pub use node::{Children, Key, Kind, Metadata, Node, Value, WalkOptions, DELETE_TAG};
pub use path::{parse_assignment, Expr, Path, Seg};
pub use rpc_error::RpcError;
pub use schema::{
    Annotation, Cbor, Condition, FeatureInfo, Issue, SKind, SNode, SchemaSet, Status, Structure,
    StructureKind, Warning, WarningClass, WarningKind, XValue, YangVersion,
};
pub use yang::{LeafType, Schema};
pub use yangdb::{Edit, EditOp, Insert, LockInfo, Store, Yangdb};
