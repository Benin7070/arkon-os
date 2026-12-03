//! Isolation domain management, capabilities, quotas, and user address-space mapping.

use hal::Platform;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::isolation::{Cap, CapSet, DomainId, IsolationError};
use hal::mem::{HhdmPhysMemory, PhysFrame, PhysMemory};
use hal::paging::{PageFlags, PageMapper};
use sched::{DomainInfo, DomainTable};

use crate::CurrentPlatform;

use super::{IrqLock, tasking, with_memory};

static DOMAINS: IrqLock<DomainTable> = IrqLock::new(DomainTable::new());

pub fn require_cap(cap: Cap) -> Result<(), IsolationError> {
    let domain = tasking::current_domain();
    DOMAINS.with(|d| d.check_cap(domain, cap))
}

pub fn create_domain(
    name: &'static str,
    caps: CapSet,
    quota_frames: usize,
) -> Result<DomainId, IsolationError> {
    require_cap(Cap::TaskControl)?;
    DOMAINS.with(|d| d.create_domain(name, caps, quota_frames, None))
}

/// Create an isolated user-space domain backed by a private lower-half page-table root.
pub fn create_user_domain(
    name: &'static str,
    caps: CapSet,
    quota_frames: usize,
) -> Result<DomainId, &'static str> {
    require_cap(Cap::TaskControl).map_err(|_| "missing TaskControl capability")?;
    let root = with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        CurrentPlatform::create_user_address_space(&mut mem.frames, &phys_mem)
    })
    .ok_or("memory runtime unavailable")?
    .map_err(|_| "failed to allocate user page-table root")?;

    match DOMAINS.with(|d| d.create_domain(name, caps, quota_frames, Some(root))) {
        Ok(dom) => Ok(dom),
        Err(_) => {
            with_memory(|mem| {
                let phys_mem = HhdmPhysMemory(mem.hhdm);
                CurrentPlatform::destroy_user_address_space(root, &phys_mem, &mut |f| {
                    let _ = mem.frames.dealloc_frame(f);
                });
            });
            Err("domain table full")
        }
    }
}

pub fn domain_info(domain: DomainId) -> Option<DomainInfo> {
    DOMAINS.with(|d| d.get(domain).copied())
}

pub fn destroy_domain(domain: DomainId) -> Result<(), IsolationError> {
    require_cap(Cap::TaskControl)?;
    let root = DOMAINS.with(|d| d.get(domain).and_then(|info| info.page_table_root));
    DOMAINS.with(|d| d.destroy_domain(domain))?;
    if let Some(user_root) = root {
        with_memory(|mem| {
            let phys_mem = HhdmPhysMemory(mem.hhdm);
            CurrentPlatform::destroy_user_address_space(user_root, &phys_mem, &mut |f| {
                let _ = mem.frames.dealloc_frame(f);
            });
        });
    }
    Ok(())
}

/// Map `code_bytes` (`user_rx` at `user_code_vaddr`) and a 4 KiB `user_rw` stack (`user_stack_vaddr`)
/// into `user_domain`'s private lower-half address space (strict `W^X`).
pub fn map_user_image(
    user_domain: DomainId,
    user_code_vaddr: u64,
    code_bytes: &[u8],
    user_stack_vaddr: u64,
) -> Result<(usize, usize), &'static str> {
    if code_bytes.len() > PAGE_SIZE as usize {
        return Err("user code payload exceeds single 4 KiB page");
    }
    let root = domain_root(user_domain).ok_or("domain has no user address space")?;

    with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        let mut user_mapper = arch_mapper_for_root(root);

        let code_frame = mem.frames.alloc_frame().map_err(|_| "oom user code")?;
        if let Some(ptr) = phys_mem.phys_to_mut_ptr(code_frame.start_address(), code_bytes.len()) {
            // SAFETY: freshly allocated zeroed frame mapped via HHDM.
            unsafe {
                core::ptr::copy_nonoverlapping(code_bytes.as_ptr(), ptr, code_bytes.len());
            }
        }
        if user_mapper
            .map_4k(
                VirtAddr::new(user_code_vaddr),
                code_frame,
                PageFlags::user_rx(),
                &mut mem.frames,
                &phys_mem,
            )
            .is_err()
        {
            let _ = mem.frames.dealloc_frame(code_frame);
            return Err("failed to map user code page");
        }

        let stack_frame = mem.frames.alloc_frame().map_err(|_| "oom user stack")?;
        if user_mapper
            .map_4k(
                VirtAddr::new(user_stack_vaddr),
                stack_frame,
                PageFlags::user_rw(),
                &mut mem.frames,
                &phys_mem,
            )
            .is_err()
        {
            let _ = mem.frames.dealloc_frame(stack_frame);
            return Err("failed to map user stack page");
        }

        Ok((
            user_code_vaddr as usize,
            (user_stack_vaddr + PAGE_SIZE) as usize,
        ))
    })
    .ok_or("memory runtime unavailable")?
}

fn arch_mapper_for_root(root: PhysFrame) -> <CurrentPlatform as Platform>::Mapper {
    #[cfg(target_arch = "x86_64")]
    {
        arch_x86_64::paging::ActivePageMapper::with_root(root)
    }
}

/// Allocate a zeroed 4 KiB frame charged to the current thread's domain capability & quota.
pub fn domain_alloc_frame() -> Result<PhysFrame, &'static str> {
    let domain = tasking::current_domain();
    DOMAINS
        .with(|d| d.charge_frames(domain, 1))
        .map_err(|err| match err {
            IsolationError::MissingCapability { .. } => "missing MemAlloc capability",
            IsolationError::QuotaExceeded { .. } => "domain memory quota exceeded",
            IsolationError::InvalidDomain => "invalid domain",
        })?;

    match with_memory(|m| m.frames.alloc_frame()) {
        Some(Ok(frame)) => Ok(frame),
        _ => {
            DOMAINS.with(|d| d.release_frames(domain, 1));
            Err("physical frame allocation failed")
        }
    }
}

/// Scrub and release a frame charged to the current thread's domain.
pub fn domain_free_frame(frame: PhysFrame) -> bool {
    let domain = tasking::current_domain();
    let freed = with_memory(|m| m.frames.dealloc_frame(frame).is_ok()).unwrap_or(false);
    if freed {
        DOMAINS.with(|d| d.release_frames(domain, 1));
    }
    freed
}

pub(super) fn domain_exists(domain: DomainId) -> bool {
    DOMAINS.with(|d| d.get(domain).is_some())
}

pub(super) fn domain_root(domain: DomainId) -> Option<PhysFrame> {
    DOMAINS.with(|d| d.get(domain).and_then(|info| info.page_table_root))
}

pub(super) fn charge_frames(domain: DomainId, count: usize) -> Result<(), IsolationError> {
    DOMAINS.with(|d| d.charge_frames(domain, count))
}

pub(super) fn release_frames(domain: DomainId, count: usize) {
    DOMAINS.with(|d| d.release_frames(domain, count));
}

pub(super) fn destroy_domain_unmanaged(domain: DomainId) {
    let user_root = DOMAINS.with(|d| {
        let root = d.get(domain).and_then(|info| info.page_table_root);
        let _ = d.destroy_domain(domain);
        root
    });
    if let Some(root) = user_root {
        with_memory(|mem| {
            let phys_mem = HhdmPhysMemory(mem.hhdm);
            CurrentPlatform::destroy_user_address_space(root, &phys_mem, &mut |f| {
                let _ = mem.frames.dealloc_frame(f);
            });
        });
    }
}
