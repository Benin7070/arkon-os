//! Bounded capability IPC and shared-memory (`Shm`) runtime synchronization.

use hal::Platform;
use hal::addr::PhysAddr;
use hal::ipc::{EndpointRights, IPC_MAX_SHM_PAGES, IpcMessage};
use hal::isolation::{Cap, DomainId};
use hal::mem::PhysFrame;
use hal::task::WaitReason;
use ipc::shm::{ShmDrop, ShmId, shm_page_count};
use ipc::{HandleId, IpcError, IpcStats, IpcTable, RecvOutcome, SendOutcome};

use crate::CurrentPlatform;

use super::{IrqLock, domains, tasking, with_memory};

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
        let wake = ipc.close_handle(domain, handle, &mut release_dropped_shm)?;
        tasking::with_scheduler(|s| {
            for tid in wake.into_iter().flatten() {
                s.wake_thread(tid);
            }
        });
        Ok(())
    })
}

/// Create a shared-memory capability object charged to `owner`'s frame quota.
pub fn shm_create_handle(
    owner: DomainId,
    size_bytes: usize,
    rights: EndpointRights,
) -> Result<HandleId, IpcError> {
    if domains::require_cap(Cap::MemAlloc).is_err() {
        return Err(IpcError::PermissionDenied);
    }
    let pages = shm_page_count(size_bytes).ok_or(IpcError::MessageTooLarge)?;
    let owner_gen = domains::domain_generation(owner).ok_or(IpcError::InvalidDomain)?;
    domains::charge_frames(owner, pages).map_err(|_| IpcError::HandleTableFull)?;

    let mut frames = [PhysFrame::containing_address(PhysAddr::new(0)); IPC_MAX_SHM_PAGES];
    let alloc_ok = with_memory(|mem| {
        for (i, slot) in frames[..pages].iter_mut().enumerate() {
            let Ok(f) = mem.frames.alloc_frame() else {
                for prev in &frames[..i] {
                    let _ = mem.frames.dealloc_frame(*prev);
                }
                return false;
            };
            *slot = f;
        }
        true
    })
    .unwrap_or(false);

    if !alloc_ok {
        domains::release_frames_for_gen(owner, owner_gen, pages);
        return Err(IpcError::EndpointTableFull);
    }

    match IPC.with(|ipc| ipc.create_shm(owner, owner_gen, &frames[..pages], rights)) {
        Ok(h) => Ok(h),
        Err(err) => {
            with_memory(|mem| {
                for f in &frames[..pages] {
                    let _ = mem.frames.dealloc_frame(*f);
                }
            });
            domains::release_frames_for_gen(owner, owner_gen, pages);
            Err(err)
        }
    }
}

pub(super) fn acquire_shm_mapping(
    domain: DomainId,
    handle: HandleId,
    required_rights: EndpointRights,
) -> Result<(ShmId, usize, [PhysFrame; IPC_MAX_SHM_PAGES]), IpcError> {
    IPC.with(|ipc| ipc.acquire_shm_mapping(domain, handle, required_rights))
}

pub(super) fn release_shm_mapping(shm_id: ShmId) {
    if let Some(drop_frames) = IPC.with(|ipc| ipc.release_shm_mapping(shm_id)) {
        release_dropped_shm(drop_frames);
    }
}

/// Send an IPC message from the current thread, blocking on `WaitReason::Ipc` if full.
pub fn ipc_send(handle: HandleId, msg: IpcMessage) -> Result<(), IpcError> {
    loop {
        let cpu = CurrentPlatform::cpu_id();
        let outcome = IPC.with(|ipc| {
            tasking::with_scheduler(|s| {
                let cur = s.current_thread_on(cpu);
                let res = ipc.try_send(cur.domain, cur.id, handle, msg);
                match res {
                    Ok(SendOutcome::WouldBlock) => {
                        let _ = s.block_current_on(cpu, WaitReason::Ipc, None);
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
            Ok(SendOutcome::Sent { wake_receiver }) => {
                if wake_receiver.is_some() {
                    tasking::maybe_nudge_idle_cpu();
                }
                return Ok(());
            }
            Ok(SendOutcome::WouldBlock) => CurrentPlatform::yield_now(),
            Err(err) => return Err(err),
        }
    }
}

/// Receive an IPC message for the current thread (`blocking=true` waits on `WaitReason::Ipc`).
pub fn ipc_recv_opt(handle: HandleId, blocking: bool) -> Result<Option<IpcMessage>, IpcError> {
    loop {
        let cpu = CurrentPlatform::cpu_id();
        let outcome = IPC.with(|ipc| {
            tasking::with_scheduler(|s| {
                let cur = s.current_thread_on(cpu);
                let res = ipc.try_recv_opt(
                    cur.domain,
                    cur.id,
                    handle,
                    blocking,
                    &mut release_dropped_shm,
                );
                match res {
                    Ok(RecvOutcome::WouldBlock) if blocking => {
                        let _ = s.block_current_on(cpu, WaitReason::Ipc, None);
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
            Ok(RecvOutcome::Received { msg, wake_sender }) => {
                if wake_sender.is_some() {
                    tasking::maybe_nudge_idle_cpu();
                }
                return Ok(Some(msg));
            }
            Ok(RecvOutcome::WouldBlock) => {
                if !blocking {
                    return Ok(None);
                }
                CurrentPlatform::yield_now();
            }
            Err(err) => return Err(err),
        }
    }
}

pub(super) fn revoke_domain_ipc(domain: DomainId) {
    IPC.with(|ipc| {
        let wake = ipc.revoke_domain(domain, &mut release_dropped_shm);
        tasking::with_scheduler(|s| {
            for tid in wake.into_iter().flatten() {
                s.wake_thread(tid);
            }
        });
    });
}

fn release_dropped_shm(drop_info: ShmDrop) {
    let count = drop_info.page_count as usize;
    with_memory(|mem| {
        for f in &drop_info.frames[..count] {
            let _ = mem.frames.dealloc_frame(*f);
        }
    });
    domains::release_frames_for_gen(drop_info.owner, drop_info.owner_gen, count);
}
