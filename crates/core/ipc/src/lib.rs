#![cfg_attr(not(test), no_std)]

//! Bounded capability-scoped Inter-Process Communication (IPC).
//!
//! Depends strictly on [`hal`] with zero heap allocation on message paths.
//! Every domain owns a private table of endpoint capability handles (`HandleId`)
//! with explicit `SEND | RECV | GRANT` rights and zero-scrubbed message rings.

pub mod endpoint;

pub use endpoint::{
    EndpointId, HandleId, IpcError, IpcStats, IpcTable, MAX_ENDPOINTS, MAX_HANDLES_PER_DOMAIN,
    QUEUE_CAP, RecvOutcome, SendOutcome,
};
