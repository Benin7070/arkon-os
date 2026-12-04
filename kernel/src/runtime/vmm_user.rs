//! Dynamic user-space virtual memory mapping (`SYS_MMAP` / `SYS_MUNMAP`) with strict `W^X`.

use hal::Platform;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::isolation::{Cap, DomainId};
use hal::mem::HhdmPhysMemory;
use hal::paging::{PageFlags, PageMapper};
use hal::syscall::{
    ERR_BAD_ADDRESS, ERR_INVALID_ARG, ERR_IO_FAILED, ERR_PERMISSION_DENIED, PROT_EXEC, PROT_WRITE,
};

use crate::CurrentPlatform;

use super::{domains, with_memory};

const USER_MMAP_BASE: u64 = 0x0000_0010_0000_0000;
const USER_MMAP_LIMIT: u64 = 0x0000_4000_0000_0000;
const MAX_MMAP_BYTES: usize = 16 * 1024 * 1024;

fn active_user_mapper(user_domain: DomainId) -> Result<<CurrentPlatform as Platform>::Mapper, i64> {
    let root = domains::domain_root(user_domain).ok_or(ERR_INVALID_ARG)?;
    if root != CurrentPlatform::current_address_space() {
        return Err(ERR_INVALID_ARG);
    }
    Ok(CurrentPlatform::active_page_mapper())
}

fn find_free_range<M: PageMapper>(
    mapper: &M,
    phys_mem: &HhdmPhysMemory,
    start: u64,
    num_pages: usize,
) -> Option<u64> {
    let mut candidate = start;
    let span = (num_pages as u64).checked_mul(PAGE_SIZE)?;
    while candidate
        .checked_add(span)
        .is_some_and(|e| e <= USER_MMAP_LIMIT)
    {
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
        let base = if addr_hint == 0 {
            find_free_range(&mapper, &phys_mem, USER_MMAP_BASE, num_pages).ok_or(ERR_IO_FAILED)?
        } else {
            if !addr_hint.is_multiple_of(PAGE_SIZE) || addr_hint < USER_MMAP_BASE {
                return Err(ERR_BAD_ADDRESS);
            }
            let span = (num_pages as u64)
                .checked_mul(PAGE_SIZE)
                .ok_or(ERR_BAD_ADDRESS)?;
            let end = addr_hint.checked_add(span).ok_or(ERR_BAD_ADDRESS)?;
            if end > USER_MMAP_LIMIT {
                return Err(ERR_BAD_ADDRESS);
            }
            for p in 0..num_pages {
                let v = VirtAddr::new(addr_hint + (p as u64) * PAGE_SIZE);
                if mapper.translate(v, &phys_mem).is_some() {
                    return Err(ERR_INVALID_ARG);
                }
            }
            addr_hint
        };

        for p in 0..num_pages {
            let v = VirtAddr::new(base + (p as u64) * PAGE_SIZE);
            let Ok(frame) = mem.frames.alloc_frame() else {
                rollback(&mut mapper, mem, base, p);
                return Err(ERR_IO_FAILED);
            };
            if mapper
                .map_4k(v, frame, flags, &mut mem.frames, &phys_mem)
                .is_err()
            {
                let _ = mem.frames.dealloc_frame(frame);
                rollback(&mut mapper, mem, base, p);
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
    if start_vaddr < USER_MMAP_BASE || end > USER_MMAP_LIMIT {
        return Err(ERR_BAD_ADDRESS);
    }

    let mut mapper = active_user_mapper(domain)?;
    let unmapped = with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        let mut count = 0usize;
        for p in 0..num_pages {
            let v = VirtAddr::new(start_vaddr + (p as u64) * PAGE_SIZE);
            if let Ok(frame) = mapper.unmap_4k(v, &phys_mem) {
                let _ = mem.frames.dealloc_frame(frame);
                count += 1;
            }
        }
        count
    })
    .unwrap_or(0);

    if unmapped > 0 {
        domains::release_frames(domain, unmapped);
    }
    Ok(())
}

fn rollback<M: PageMapper>(
    mapper: &mut M,
    mem: &mut super::MemoryRuntime,
    base: u64,
    pages: usize,
) {
    let phys_mem = HhdmPhysMemory(mem.hhdm);
    for p in 0..pages {
        let v = VirtAddr::new(base + (p as u64) * PAGE_SIZE);
        if let Ok(frame) = mapper.unmap_4k(v, &phys_mem) {
            let _ = mem.frames.dealloc_frame(frame);
        }
    }
}
