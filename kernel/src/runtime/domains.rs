//! Isolation domain management, capabilities, quotas, and user address-space mapping.

use elf::{ArchMachine, Elf64Image};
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

/// Validate and map a static `ELF64` executable with strict `W^X`, a 16 KiB stack, and optional args.
///
/// Returns `(entry_vaddr, user_stack_top, initial_rdi_arg_ptr)`.
pub fn map_elf_image(
    user_domain: DomainId,
    elf_bytes: &[u8],
    args: &[u8],
) -> Result<(usize, usize, usize), &'static str> {
    const USER_STACK_BASE: u64 = 0x0000_0000_0080_0000;
    const USER_STACK_PAGES: usize = 4;

    if args.len() > hal::syscall::SPAWN_MAX_ARGS {
        return Err("process argument payload too large");
    }

    let arch = ArchMachine::current().ok_or("unsupported target architecture")?;
    let image = Elf64Image::parse(elf_bytes, arch).map_err(|_| "invalid or unsafe ELF64 image")?;
    let root = domain_root(user_domain).ok_or("domain has no user address space")?;

    let guard_start = USER_STACK_BASE - PAGE_SIZE;
    let stack_end = USER_STACK_BASE + (USER_STACK_PAGES as u64) * PAGE_SIZE;
    let mut total_pages = USER_STACK_PAGES;
    for seg in image.segments() {
        let start_page = seg.vaddr & !(PAGE_SIZE - 1);
        let end_page = (seg.vaddr + seg.mem_size as u64).div_ceil(PAGE_SIZE) * PAGE_SIZE;
        if start_page < stack_end && guard_start < end_page {
            return Err("ELF segment overlaps user stack region");
        }
        total_pages += ((end_page - start_page) / PAGE_SIZE) as usize;
    }

    charge_frames(user_domain, total_pages).map_err(|err| match err {
        hal::isolation::IsolationError::MissingCapability { .. } => {
            "missing MemAlloc capability for ELF image"
        }
        hal::isolation::IsolationError::QuotaExceeded { .. } => {
            "domain quota exceeded for ELF image"
        }
        hal::isolation::IsolationError::InvalidDomain => "invalid domain for ELF image",
    })?;

    let map_res = with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        let mut user_mapper = arch_mapper_for_root(root);

        for seg in image.segments() {
            let seg_bytes = image.segment_bytes(seg);
            let seg_start = seg.vaddr;
            let seg_file_end = seg.vaddr + seg.file_size as u64;
            let start_page = seg_start & !(PAGE_SIZE - 1);
            let end_page = (seg.vaddr + seg.mem_size as u64).div_ceil(PAGE_SIZE) * PAGE_SIZE;

            let mut page = start_page;
            while page < end_page {
                let frame = mem.frames.alloc_frame().map_err(|_| "oom elf page")?;
                let copy_start = page.max(seg_start);
                let copy_end = (page + PAGE_SIZE).min(seg_file_end);
                if copy_start < copy_end {
                    let page_off = (copy_start - page) as usize;
                    let file_off = (copy_start - seg_start) as usize;
                    let len = (copy_end - copy_start) as usize;
                    if let Some(ptr) =
                        phys_mem.phys_to_mut_ptr(frame.start_address(), PAGE_SIZE as usize)
                    {
                        // SAFETY: newly zeroed 4 KiB frame via HHDM; `page_off + len <= PAGE_SIZE`.
                        unsafe {
                            core::ptr::copy_nonoverlapping(
                                seg_bytes[file_off..].as_ptr(),
                                ptr.add(page_off),
                                len,
                            );
                        }
                    }
                }
                if user_mapper
                    .map_4k(
                        VirtAddr::new(page),
                        frame,
                        seg.flags,
                        &mut mem.frames,
                        &phys_mem,
                    )
                    .is_err()
                {
                    let _ = mem.frames.dealloc_frame(frame);
                    return Err("failed to map ELF segment page");
                }
                page += PAGE_SIZE;
            }
        }

        let mut initial_sp = stack_end as usize;
        let mut initial_arg = 0usize;
        for p in 0..USER_STACK_PAGES {
            let frame = mem.frames.alloc_frame().map_err(|_| "oom user stack")?;
            let virt = VirtAddr::new(USER_STACK_BASE + (p as u64) * PAGE_SIZE);
            if p + 1 == USER_STACK_PAGES && !args.is_empty() {
                let frame_bytes = ((8 + args.len()) + 15) & !15;
                let off_in_page = (PAGE_SIZE as usize) - frame_bytes;
                if let Some(ptr) =
                    phys_mem.phys_to_mut_ptr(frame.start_address(), PAGE_SIZE as usize)
                {
                    // SAFETY: newly zeroed top stack frame; `off_in_page + 8 + args.len() <= PAGE_SIZE`.
                    unsafe {
                        let base = ptr.add(off_in_page);
                        (base as *mut u64).write_unaligned(args.len() as u64);
                        core::ptr::copy_nonoverlapping(args.as_ptr(), base.add(8), args.len());
                    }
                    initial_sp = (stack_end - frame_bytes as u64) as usize;
                    initial_arg = initial_sp;
                }
            }
            if user_mapper
                .map_4k(
                    virt,
                    frame,
                    PageFlags::user_rw(),
                    &mut mem.frames,
                    &phys_mem,
                )
                .is_err()
            {
                let _ = mem.frames.dealloc_frame(frame);
                return Err("failed to map user stack page");
            }
        }

        Ok((image.entry as usize, initial_sp, initial_arg))
    });

    match map_res {
        Some(Ok(entry_and_stack)) => Ok(entry_and_stack),
        Some(Err(err)) => {
            release_frames(user_domain, total_pages);
            Err(err)
        }
        None => {
            release_frames(user_domain, total_pages);
            Err("memory runtime unavailable")
        }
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

pub(super) fn domain_generation(domain: DomainId) -> Option<u32> {
    DOMAINS.with(|d| d.get(domain).map(|info| info.generation))
}

pub(super) fn charge_frames(domain: DomainId, count: usize) -> Result<(), IsolationError> {
    DOMAINS.with(|d| d.charge_frames(domain, count))
}

pub(super) fn release_frames(domain: DomainId, count: usize) {
    DOMAINS.with(|d| d.release_frames(domain, count));
}

pub(super) fn release_frames_for_gen(domain: DomainId, expected_gen: u32, count: usize) {
    DOMAINS.with(|d| d.release_frames_for_gen(domain, expected_gen, count));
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
