//! IPC: the hub, the peer client, the session layer, the wire format and the transports
//! (docs/ipc-design.md).

/// Channel addresses.
pub mod addr;
#[allow(dead_code)] // the hub and the peer use it in the next step
pub(crate) mod delta;
#[cfg(test)]
mod delta_tests;
#[allow(dead_code)] // used by the hub, built in the next step
pub(crate) mod directory;
#[allow(dead_code)] // used by the hub, built in the next step
pub(crate) mod handshake;
/// The hub.
pub mod hub;
#[allow(dead_code)] // used by the hub, built in the next step
pub(crate) mod local;
pub(crate) mod message;
pub(crate) mod op;
/// A peer of the hub.
pub mod peer;
#[allow(dead_code)] // used by the hub, built in the next step
pub(crate) mod session;
pub(crate) mod transport;
#[allow(dead_code)] // used by the session and the hub, built in the next steps
pub(crate) mod wire;
