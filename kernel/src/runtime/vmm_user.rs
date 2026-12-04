//! Dynamic anonymous `mmap` and shared-memory (`Shm`) user virtual mappings with strict `W^X`.

use hal::Platform;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::ipc::EndpointRights;
use hal::isolation::{Cap, DomainId};
use hal::mem::HhdmPhysMemory;
use hal::paging::{PageFlags, PageMapper};
use hal::syscall::{
    ERR_BAD_ADDRESS, ERR_INVALID_ARG, ERR_IO_FAILED, ERR_IPC_FAILED, ERR_PERMISSION_DENIED,
    PROT_EXEC, PROT_WRITE,
};
use ipc::{HandleId, IpcError, MAX_DOMAINS, ShmId};

use crate::CurrentPlatform;

use super::{IrqLock, domains, ipc_rt, with_memory};

const USER_MMAP_BASE: u64 = 0x0000_0010_0000_0000;
const USER_SHM_BASE: u64 = 0x0000_0020_0000_0000;
const USER_MMAP_LIMIT: u64 = 0x0000_4000_0000_0000;
const MAX_MMAP_BYTES: usize = 16 * 1024 * 1024;
const MAX_SHM_MAPS_PER_DOMAIN: usize = 8;

#[derive(Clone, Copy)]
struct ShmMapSlot {
    shm_id: ShmId,
    vaddr: u64,
    pages: usize,
}

static SHM_MAPS: IrqLock<[[Option<ShmMapSlot>; MAX_SHM_MAPS_PER_DOMAIN]; MAX_DOMAINS]> =
    IrqLock::new([[None; MAX_SHM_MAPS_PER_DOMAIN]; MAX_DOMAINS]);

fn mapper_for_domain(domain: DomainId) -> Result<<CurrentPlatform as Platform>::Mapper, i64> {
    let root = domains::domain_root(domain).ok_or(ERR_INVALID_ARG)?;
    #[cfg(target_arch = "x86_64")]
    {
        Ok(arch_x86_64::paging::ActivePageMapper::with_root(root))
    }
}

fn active_user_mapper(domain: DomainId) -> Result<<CurrentPlatform as Platform>::Mapper, i64> {
    let root = domains::domain_root(domain).ok_or(ERR_INVALID_ARG)?;
    if root != CurrentPlatform::current_address_space() {
        return Err(ERR_INVALID_ARG);
    }
    Ok(CurrentPlatform::active_page_mapper())
}

fn find_free_range<M: PageMapper>(
    mapper: &M,
    phys_mem: &HhdmPhysMemory,
    start: u64,
    limit: u64,
    num_pages: usize,
) -> Option<u64> {
    let mut candidate = start;
    let span = (num_pages as u64).checked_mul(PAGE_SIZE)?;
    while candidate.checked_add(span).is_some_and(|e| e <= limit) {
        let mut ok = true;
        for p in 0..num_pages {
            let v = VirtAddr::new(candidate + (p as u64) * PAGE_SIZE);
            if mapper.translate(v, phys_mem).is_some() {
                candidate = v.as_u64() + PAGE_SIZE;
                ok = false;
                break;
            }
        }
        if ok {
            return Some(candidate);
        }
    }
    None
}

fn resolve_map_base<M: PageMapper>(
    mapper: &M,
    phys_mem: &HhdmPhysMemory,
    addr_hint: u64,
    region_min: u64,
    region_max: u64,
    num_pages: usize,
) -> Result<u64, i64> {
    if addr_hint == 0 {
        return find_free_range(mapper, phys_mem, region_min, region_max, num_pages)
            .ok_or(ERR_IO_FAILED);
    }
    if !addr_hint.is_multiple_of(PAGE_SIZE) || addr_hint < region_min {
        return Err(ERR_BAD_ADDRESS);
    }
    let span = (num_pages as u64)
        .checked_mul(PAGE_SIZE)
        .ok_or(ERR_BAD_ADDRESS)?;
    let end = addr_hint.checked_add(span).ok_or(ERR_BAD_ADDRESS)?;
    if end > region_max {
        return Err(ERR_BAD_ADDRESS);
    }
    for p in 0..num_pages {
        let v = VirtAddr::new(addr_hint + (p as u64) * PAGE_SIZE);
        if mapper.translate(v, phys_mem).is_some() {
            return Err(ERR_INVALID_ARG);
        }
    }
    Ok(addr_hint)
}

/// Map `size_bytes` of anonymous zeroed `W^X` memory into the current user domain.
pub fn mmap_user_pages(
    domain: DomainId,
    addr_hint: u64,
    size_bytes: usize,
    prot: u64,
) -> Result<u64, i64> {
    if domains::require_cap(Cap::MemAlloc).is_err() {
        return Err(ERR_PERMISSION_DENIED);
    }
    if size_bytes == 0 || size_bytes > MAX_MMAP_BYTES {
        return Err(ERR_INVALID_ARG);
    }
    let want_write = (prot & PROT_WRITE) != 0;
    let want_exec = (prot & PROT_EXEC) != 0;
    if want_write && want_exec {
        return Err(ERR_INVALID_ARG);
    }
    let flags = if want_exec {
        PageFlags::user_rx()
    } else if want_write {
        PageFlags::user_rw()
    } else {
        PageFlags::user_ro()
    };

    let num_pages = size_bytes.div_ceil(PAGE_SIZE as usize);
    let mut mapper = active_user_mapper(domain)?;
    domains::charge_frames(domain, num_pages).map_err(|_| ERR_IO_FAILED)?;

    let res = with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        let base = resolve_map_base(
            &mapper,
            &phys_mem,
            addr_hint,
            USER_MMAP_BASE,
            USER_SHM_BASE,
            num_pages,
        )?;

        for p in 0..num_pages {
            let v = VirtAddr::new(base + (p as u64) * PAGE_SIZE);
            let Ok(frame) = mem.frames.alloc_frame() else {
                unmap_range(&mut mapper, mem, base, p, true);
                return Err(ERR_IO_FAILED);
            };
            if mapper
                .map_4k(v, frame, flags, &mut mem.frames, &phys_mem)
                .is_err()
            {
                let _ = mem.frames.dealloc_frame(frame);
                unmap_range(&mut mapper, mem, base, p, true);
                return Err(ERR_IO_FAILED);
            }
        }
        Ok(base)
    });

    match res {
        Some(Ok(base)) => Ok(base),
        Some(Err(code)) => {
            domains::release_frames(domain, num_pages);
            Err(code)
        }
        None => {
            domains::release_frames(domain, num_pages);
            Err(ERR_IO_FAILED)
        }
    }
}

/// Unmap and zero-scrub dynamic anonymous pages in `[start_vaddr, start_vaddr + size_bytes)`.
pub fn munmap_user_pages(domain: DomainId, start_vaddr: u64, size_bytes: usize) -> Result<(), i64> {
    if domains::require_cap(Cap::MemAlloc).is_err() {
        return Err(ERR_PERMISSION_DENIED);
    }
    if size_bytes == 0 || size_bytes > MAX_MMAP_BYTES || !start_vaddr.is_multiple_of(PAGE_SIZE) {
        return Err(ERR_INVALID_ARG);
    }
    let num_pages = size_bytes.div_ceil(PAGE_SIZE as usize);
    let span = (num_pages as u64)
        .checked_mul(PAGE_SIZE)
        .ok_or(ERR_BAD_ADDRESS)?;
    let end = start_vaddr.checked_add(span).ok_or(ERR_BAD_ADDRESS)?;
    if start_vaddr < USER_MMAP_BASE || end > USER_SHM_BASE {
        return Err(ERR_BAD_ADDRESS);
    }

    let mut mapper = active_user_mapper(domain)?;
    let unmapped =
        with_memory(|mem| unmap_range(&mut mapper, mem, start_vaddr, num_pages, true)).unwrap_or(0);
    if unmapped > 0 {
        CurrentPlatform::broadcast_tlb_shootdown();
        domains::release_frames(domain, unmapped);
    }
    Ok(())
}

/// Map a shared-memory (`Shm`) capability handle into the current user domain (`W^X` non-exec).
pub fn shm_map_user(
    domain: DomainId,
    handle: HandleId,
    addr_hint: u64,
    prot: u64,
) -> Result<u64, i64> {
    if (prot & PROT_EXEC) != 0 {
        return Err(ERR_INVALID_ARG);
    }
    let want_write = (prot & PROT_WRITE) != 0;
    let req_rights = if want_write {
        EndpointRights::READ.union(EndpointRights::WRITE)
    } else {
        EndpointRights::READ
    };
    let flags = if want_write {
        PageFlags::user_rw()
    } else {
        PageFlags::user_ro()
    };

    let (shm_id, num_pages, frames) = ipc_rt::acquire_shm_mapping(domain, handle, req_rights)
        .map_err(|err| match err {
            IpcError::PermissionDenied => ERR_PERMISSION_DENIED,
            _ => ERR_IPC_FAILED,
        })?;

    let mut mapper = match active_user_mapper(domain) {
        Ok(m) => m,
        Err(code) => {
            ipc_rt::release_shm_mapping(shm_id);
            return Err(code);
        }
    };

    let map_res = with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        let base = resolve_map_base(
            &mapper,
            &phys_mem,
            addr_hint,
            USER_SHM_BASE,
            USER_MMAP_LIMIT,
            num_pages,
        )?;
        for (p, frame) in frames[..num_pages].iter().enumerate() {
            let v = VirtAddr::new(base + (p as u64) * PAGE_SIZE);
            if mapper
                .map_4k(v, *frame, flags, &mut mem.frames, &phys_mem)
                .is_err()
            {
                unmap_range(&mut mapper, mem, base, p, false);
                return Err(ERR_IO_FAILED);
            }
        }
        Ok(base)
    });

    let Ok(base) = map_res.unwrap_or(Err(ERR_IO_FAILED)) else {
        ipc_rt::release_shm_mapping(shm_id);
        return Err(map_res.unwrap_or(Err(ERR_IO_FAILED)).unwrap_err());
    };

    let recorded = SHM_MAPS.with(|tables| {
        let Some(table) = tables.get_mut(domain.0 as usize) else {
            return false;
        };
        if let Some(slot) = table.iter_mut().find(|s| s.is_none()) {
            *slot = Some(ShmMapSlot {
                shm_id,
                vaddr: base,
                pages: num_pages,
            });
            true
        } else {
            false
        }
    });
    if !recorded {
        let _ = with_memory(|mem| unmap_range(&mut mapper, mem, base, num_pages, false));
        ipc_rt::release_shm_mapping(shm_id);
        return Err(ERR_IPC_FAILED);
    }

    Ok(base)
}

/// Unmap a shared-memory region starting at `start_vaddr` from `domain`.
pub fn shm_unmap_user(domain: DomainId, start_vaddr: u64) -> Result<(), i64> {
    if !start_vaddr.is_multiple_of(PAGE_SIZE) || start_vaddr < USER_SHM_BASE {
        return Err(ERR_BAD_ADDRESS);
    }
    let slot = SHM_MAPS.with(|tables| {
        let table = tables.get_mut(domain.0 as usize)?;
        for entry in table.iter_mut() {
            if entry.is_some_and(|m| m.vaddr == start_vaddr) {
                return entry.take();
            }
        }
        None
    });
    let Some(mapping) = slot else {
        return Err(ERR_INVALID_ARG);
    };

    let mut mapper = active_user_mapper(domain)?;
    let _ = with_memory(|mem| unmap_range(&mut mapper, mem, mapping.vaddr, mapping.pages, false));
    CurrentPlatform::broadcast_tlb_shootdown();
    ipc_rt::release_shm_mapping(mapping.shm_id);
    Ok(())
}

/// Unmap all `Shm` regions from a dying `domain` before `destroy_user_address_space` runs.
pub(super) fn cleanup_domain_shm(domain: DomainId) {
    let mut removed = [None; MAX_SHM_MAPS_PER_DOMAIN];
    SHM_MAPS.with(|tables| {
        if let Some(table) = tables.get_mut(domain.0 as usize) {
            removed = *table;
            table.fill(None);
        }
    });
    if let Ok(mut mapper) = mapper_for_domain(domain) {
        let _ = with_memory(|mem| {
            for slot in removed.into_iter().flatten() {
                let _ = unmap_range(&mut mapper, mem, slot.vaddr, slot.pages, false);
            }
        });
    }
    for slot in removed.into_iter().flatten() {
        ipc_rt::release_shm_mapping(slot.shm_id);
    }
}

fn unmap_range<M: PageMapper>(
    mapper: &mut M,
    mem: &mut super::MemoryRuntime,
    base: u64,
    pages: usize,
    dealloc_frames: bool,
) -> usize {
    let phys_mem = HhdmPhysMemory(mem.hhdm);
    let mut unmapped = 0usize;
    for p in 0..pages {
        let v = VirtAddr::new(base + (p as u64) * PAGE_SIZE);
        if let Ok(frame) = mapper.unmap_4k(v, &phys_mem) {
            if dealloc_frames {
                let _ = mem.frames.dealloc_frame(frame);
            }
            unmapped += 1;
        }
    }
    unmapped
}
