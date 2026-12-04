//! Capability-scoped bounded IPC and zero-copy shared memory (`Shm`) crate.

#![cfg_attr(not(test), no_std)]

pub mod endpoint;
pub mod shm;

pub use endpoint::{
    EndpointId, HandleId, IpcError, IpcStats, IpcTable, MAX_DOMAINS, MAX_ENDPOINTS,
    MAX_HANDLES_PER_DOMAIN, MAX_WAITERS, QUEUE_CAP, RecvOutcome, SendOutcome, ShmReleaseList,
};
pub use shm::{MAX_SHM_OBJECTS, ShmDrop, ShmId};
