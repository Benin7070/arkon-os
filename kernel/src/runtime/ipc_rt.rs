//! Bounded capability IPC runtime and blocking send/receive synchronization.

use hal::Platform;
use hal::ipc::{EndpointRights, IpcMessage};
use hal::isolation::DomainId;
use hal::task::WaitReason;
use ipc::{HandleId, IpcError, IpcStats, IpcTable, RecvOutcome, SendOutcome};

use crate::CurrentPlatform;

use super::{IrqLock, tasking};

static IPC: IrqLock<IpcTable> = IrqLock::new(IpcTable::new());

pub fn ipc_stats() -> IpcStats {
    IPC.with(|ipc| ipc.stats())
}

pub fn ipc_create_endpoint(owner: DomainId, rights: EndpointRights) -> Result<HandleId, IpcError> {
    IPC.with(|ipc| ipc.create_endpoint(owner, rights))
}

pub fn ipc_grant_handle(
    from: DomainId,
    src_handle: HandleId,
    to: DomainId,
    mask: EndpointRights,
) -> Result<HandleId, IpcError> {
    IPC.with(|ipc| ipc.grant_handle(from, src_handle, to, mask))
}

pub fn ipc_close_handle(domain: DomainId, handle: HandleId) -> Result<(), IpcError> {
    IPC.with(|ipc| {
        let wake = ipc.close_handle(domain, handle)?;
        tasking::with_scheduler(|s| {
            for tid in wake.into_iter().flatten() {
                s.wake_thread(tid);
            }
        });
        Ok(())
    })
}

/// Send an IPC message from the current thread, blocking on `WaitReason::Ipc` if full.
pub fn ipc_send(handle: HandleId, msg: IpcMessage) -> Result<(), IpcError> {
    loop {
        let outcome = IPC.with(|ipc| {
            tasking::with_scheduler(|s| {
                let cur = s.current_thread();
                let res = ipc.try_send(cur.domain, cur.id, handle, msg);
                match res {
                    Ok(SendOutcome::WouldBlock) => {
                        let _ = s.block_current(WaitReason::Ipc, None);
                    }
                    Ok(SendOutcome::Sent {
                        wake_receiver: Some(rx),
                    }) => {
                        s.wake_thread(rx);
                    }
                    _ => {}
                }
                res
            })
        });
        match outcome {
            Ok(SendOutcome::Sent { .. }) => return Ok(()),
            Ok(SendOutcome::WouldBlock) => CurrentPlatform::yield_now(),
            Err(err) => return Err(err),
        }
    }
}

/// Receive an IPC message for the current thread, blocking on `WaitReason::Ipc` if empty.
pub fn ipc_recv(handle: HandleId) -> Result<IpcMessage, IpcError> {
    loop {
        let outcome = IPC.with(|ipc| {
            tasking::with_scheduler(|s| {
                let cur = s.current_thread();
                let res = ipc.try_recv(cur.domain, cur.id, handle);
                match res {
                    Ok(RecvOutcome::WouldBlock) => {
                        let _ = s.block_current(WaitReason::Ipc, None);
                    }
                    Ok(RecvOutcome::Received {
                        wake_sender: Some(tx),
                        ..
                    }) => {
                        s.wake_thread(tx);
                    }
                    _ => {}
                }
                res
            })
        });
        match outcome {
            Ok(RecvOutcome::Received { msg, .. }) => return Ok(msg),
            Ok(RecvOutcome::WouldBlock) => CurrentPlatform::yield_now(),
            Err(err) => return Err(err),
        }
    }
}

pub(super) fn revoke_domain_ipc(domain: DomainId) {
    IPC.with(|ipc| {
        let wake = ipc.revoke_domain(domain);
        tasking::with_scheduler(|s| {
            for tid in wake.into_iter().flatten() {
                s.wake_thread(tid);
            }
        });
    });
}
