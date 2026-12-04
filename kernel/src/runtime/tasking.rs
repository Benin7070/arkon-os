//! SMP preemptive priority scheduler glue, guard-paged thread stacks, and thread lifecycle.

use core::cell::UnsafeCell;

use hal::Platform;
use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::ipc::EndpointRights;
use hal::isolation::{Cap, CapSet, DomainId};
use hal::mem::HhdmPhysMemory;
use hal::paging::{PageFlags, PageMapper};
use hal::task::{Priority, TaskEntry, ThreadId, WaitReason};
use ipc::HandleId;
use sched::{MAX_THREADS, SchedStats, Scheduler, ThreadControlBlock};

use crate::CurrentPlatform;

use super::{IrqLock, MemoryRuntime, domains, ipc_rt, kernel_root_frame, with_memory};

pub const TIMER_HZ: u32 = 100;
const TASK_STACK_BASE: u64 = 0xffff_ff80_1000_0000;
const GUARD_PAGES: usize = 1;
const STACK_PAGES: usize = 4; // 16 KiB per thread + 4 KiB unmapped guard page
const SLOT_STRIDE: u64 = ((GUARD_PAGES + STACK_PAGES) as u64) * PAGE_SIZE;
const IDLE_STACK_SIZE: usize = 8192;

#[repr(C, align(16))]
struct IdleStack([u8; IDLE_STACK_SIZE]);
struct SyncIdleStack(UnsafeCell<IdleStack>);
// SAFETY: accessed once during BSP init and exclusively by thread#0 (`idle-0`).
unsafe impl Sync for SyncIdleStack {}

static IDLE_STACK: SyncIdleStack = SyncIdleStack(UnsafeCell::new(IdleStack([0; IDLE_STACK_SIZE])));
static SCHED: IrqLock<Scheduler> = IrqLock::new(Scheduler::new());
static EXIT_CODES: IrqLock<[i32; sched::MAX_DOMAINS]> = IrqLock::new([0; sched::MAX_DOMAINS]);

extern "C" fn idle_thread_entry(_arg: usize) -> ! {
    loop {
        CurrentPlatform::wait_for_interrupt();
    }
}

pub fn init_idle_thread() {
    let stack_top = (IDLE_STACK.0.get() as usize) + IDLE_STACK_SIZE;
    // SAFETY: `IDLE_STACK` is static, 16-byte aligned, writable, and reserved for `idle-0`.
    let saved_sp = unsafe { CurrentPlatform::prepare_task_stack(stack_top, idle_thread_entry, 0) };
    SCHED.with(|s| s.init_idle_on(0, saved_sp));
}

pub fn init_ap_idle(cpu_id: usize) {
    SCHED.with(|s| s.init_idle_on(cpu_id, 0));
}

pub fn current_domain() -> DomainId {
    let cpu = CurrentPlatform::cpu_id();
    SCHED.with(|s| s.current_thread_on(cpu).domain)
}

pub fn current_thread_id() -> ThreadId {
    let cpu = CurrentPlatform::cpu_id();
    SCHED.with(|s| s.current_thread_on(cpu).id)
}

pub(super) fn with_scheduler<R>(f: impl FnOnce(&mut Scheduler) -> R) -> R {
    SCHED.with(f)
}

/// Nudge another idle core via reschedule IPI if one is sleeping while work awaits.
pub(super) fn maybe_nudge_idle_cpu() {
    let cpu = CurrentPlatform::cpu_id();
    if let Some(target) = SCHED.with(|s| s.idle_cpu_to_nudge(cpu)) {
        CurrentPlatform::send_reschedule_ipi(target);
    }
}

/// Block the calling thread on `WaitReason::Io` under caller-verified condition.
pub fn block_current_io_locked() {
    let cpu = CurrentPlatform::cpu_id();
    SCHED.with(|s| {
        let _ = s.block_current_on(cpu, WaitReason::Io, None);
    });
}

/// Wake `tid` (e.g. from device IRQ handler) and nudge an idle remote core if needed.
pub fn wake_thread_and_nudge(tid: ThreadId) {
    let cpu = CurrentPlatform::cpu_id();
    let nudge = SCHED.with(|s| {
        s.wake_thread(tid);
        s.idle_cpu_to_nudge(cpu)
    });
    if let Some(target) = nudge {
        CurrentPlatform::send_reschedule_ipi(target);
    }
}

/// Block the current thread for `ticks` timer interrupts, yielding the CPU immediately.
pub fn sleep_ticks(ticks: u64) {
    let cpu = CurrentPlatform::cpu_id();
    let ok = SCHED.with(|s| {
        s.block_current_on(cpu, WaitReason::Timer, Some(ticks))
            .is_ok()
    });
    if ok {
        CurrentPlatform::yield_now();
    }
}

/// Sleep for approximately `ms` milliseconds using the kernel timer.
pub fn sleep_ms(ms: u64) {
    let ticks = (ms.saturating_mul(TIMER_HZ as u64)).div_ceil(1000).max(1);
    sleep_ticks(ticks);
}

fn allocate_guard_stack(
    caller_domain: DomainId,
    slot_idx: usize,
) -> Result<(u64, u64), &'static str> {
    domains::charge_frames(caller_domain, STACK_PAGES)
        .map_err(|_| "caller domain lacks MemAlloc or quota for thread stack")?;

    let guard_base = TASK_STACK_BASE + (slot_idx as u64) * SLOT_STRIDE;
    let stack_base = guard_base + (GUARD_PAGES as u64) * PAGE_SIZE;
    let stack_top = stack_base + (STACK_PAGES as u64) * PAGE_SIZE;

    let map_res = with_memory(|mem| {
        let phys_mem = HhdmPhysMemory(mem.hhdm);
        for page in 0..STACK_PAGES {
            let virt = VirtAddr::new(stack_base + (page as u64) * PAGE_SIZE);
            let Ok(frame) = mem.frames.alloc_frame() else {
                rollback_stack_pages(mem, stack_base, page);
                return Err("out of physical frames for thread stack");
            };
            if mem
                .mapper
                .map_4k(
                    virt,
                    frame,
                    PageFlags::kernel_rw(),
                    &mut mem.frames,
                    &phys_mem,
                )
                .is_err()
            {
                let _ = mem.frames.dealloc_frame(frame);
                rollback_stack_pages(mem, stack_base, page);
                return Err("failed to map thread stack page");
            }
        }
        Ok(())
    });

    if !matches!(map_res, Some(Ok(()))) {
        domains::release_frames(caller_domain, STACK_PAGES);
        return Err("failed to map guard-paged thread stack");
    }

    Ok((guard_base, stack_top))
}

/// Spawn a new kernel-mode thread inside `target_domain` with a guard-paged 16 KiB stack.
pub fn spawn_thread(
    name: &'static str,
    target_domain: DomainId,
    priority: Priority,
    entry: TaskEntry,
    arg: usize,
) -> Result<ThreadId, &'static str> {
    domains::require_cap(Cap::TaskControl).map_err(|_| "missing TaskControl capability")?;
    if priority == Priority::Idle {
        return Err("cannot spawn thread in Idle band");
    }
    if !domains::domain_exists(target_domain) {
        return Err("invalid target domain");
    }

    let caller_domain = current_domain();
    let Some(slot_idx) = SCHED.with(|s| s.first_free_slot()) else {
        return Err("scheduler thread table full");
    };

    let (guard_base, stack_top) = allocate_guard_stack(caller_domain, slot_idx)?;
    // SAFETY: `stack_top` is backed by mapped RW/NX stack pages and 16-byte aligned.
    let saved_sp = unsafe { CurrentPlatform::prepare_task_stack(stack_top as usize, entry, arg) };

    let res = SCHED.with(|s| {
        s.insert_at_slot(
            slot_idx,
            name,
            target_domain,
            caller_domain,
            false,
            priority,
            saved_sp,
            stack_top,
            guard_base,
            STACK_PAGES,
        )
        .map_err(|_| "scheduler slot race")
    });
    if res.is_ok() {
        maybe_nudge_idle_cpu();
    }
    res
}

/// Spawn an unprivileged Ring 3 user thread inside an isolated `user_domain`.
pub fn spawn_user_thread(
    name: &'static str,
    user_domain: DomainId,
    priority: Priority,
    user_entry: usize,
    user_stack_top: usize,
    arg: usize,
) -> Result<ThreadId, &'static str> {
    domains::require_cap(Cap::TaskControl).map_err(|_| "missing TaskControl capability")?;
    if priority == Priority::Idle {
        return Err("cannot spawn thread in Idle band");
    }
    if domains::domain_root(user_domain).is_none() {
        return Err("target domain has no user address space");
    }

    let caller_domain = current_domain();
    let Some(slot_idx) = SCHED.with(|s| s.first_free_slot()) else {
        return Err("scheduler thread table full");
    };

    let (guard_base, stack_top) = allocate_guard_stack(caller_domain, slot_idx)?;
    // SAFETY: `stack_top` is backed by mapped RW/NX kernel stack pages and 16-byte aligned.
    let saved_sp = unsafe {
        CurrentPlatform::prepare_user_stack(stack_top as usize, user_entry, user_stack_top, arg)
    };

    let res = SCHED.with(|s| {
        s.insert_at_slot(
            slot_idx,
            name,
            user_domain,
            caller_domain,
            true,
            priority,
            saved_sp,
            stack_top,
            guard_base,
            STACK_PAGES,
        )
        .map_err(|_| "scheduler slot race")
    });
    if res.is_ok() {
        maybe_nudge_idle_cpu();
    }
    res
}

/// Create an isolated domain, map `elf_bytes` + `args`, optionally grant handles, and spawn its Ring 3 thread.
pub fn spawn_elf_app(
    name: &'static str,
    elf_bytes: &[u8],
    args: &[u8],
    caps: CapSet,
    quota_frames: usize,
    bootstrap: &[(HandleId, EndpointRights)],
) -> Result<(DomainId, ThreadId), &'static str> {
    let caller_domain = current_domain();
    let child_dom = domains::create_user_domain(name, caps, quota_frames)?;
    EXIT_CODES.with(|codes| {
        if let Some(slot) = codes.get_mut(child_dom.0 as usize) {
            *slot = 0;
        }
    });

    let (entry, stack_top, arg_ptr) = match domains::map_elf_image(child_dom, elf_bytes, args) {
        Ok(res) => res,
        Err(err) => {
            let _ = domains::destroy_domain(child_dom);
            return Err(err);
        }
    };

    for &(src_handle, rights) in bootstrap {
        if ipc_rt::ipc_grant_handle(caller_domain, src_handle, child_dom, rights).is_err() {
            ipc_rt::revoke_domain_ipc(child_dom);
            let _ = domains::destroy_domain(child_dom);
            return Err("failed to grant bootstrap IPC handle");
        }
    }

    match spawn_user_thread(name, child_dom, Priority::Normal, entry, stack_top, arg_ptr) {
        Ok(tid) => Ok((child_dom, tid)),
        Err(err) => {
            ipc_rt::revoke_domain_ipc(child_dom);
            let _ = domains::destroy_domain(child_dom);
            Err(err)
        }
    }
}

/// Wait until a child domain exits and is reaped, returning its recorded exit code.
pub fn wait_domain(target: DomainId) -> i32 {
    if target.0 == 0 || target == current_domain() {
        return -1;
    }
    while domains::domain_exists(target) {
        sleep_ms(10);
        let _ = reap_exited_threads();
    }
    EXIT_CODES.with(|codes| codes.get(target.0 as usize).copied().unwrap_or(0))
}

fn rollback_stack_pages(mem: &mut MemoryRuntime, stack_base: u64, pages: usize) {
    let phys_mem = HhdmPhysMemory(mem.hhdm);
    for p in 0..pages {
        let virt = VirtAddr::new(stack_base + (p as u64) * PAGE_SIZE);
        if let Ok(frame) = mem.mapper.unmap_4k(virt, &phys_mem) {
            let _ = mem.frames.dealloc_frame(frame);
        }
    }
}

/// Mark the current thread exited with status `code` and yield away permanently.
pub fn exit_current_thread_with_code(code: i32) -> ! {
    let cpu = CurrentPlatform::cpu_id();
    let dom = SCHED.with(|s| {
        let d = s.current_thread_on(cpu).domain;
        let _ = s.mark_current_exited_on(cpu);
        d
    });
    if dom.0 != 0 {
        EXIT_CODES.with(|codes| {
            if let Some(slot) = codes.get_mut(dom.0 as usize) {
                *slot = code;
            }
        });
    }
    loop {
        CurrentPlatform::yield_now();
        CurrentPlatform::wait_for_interrupt();
    }
}

/// Mark the current thread exited and yield until the scheduler switches away.
pub fn exit_current_thread() -> ! {
    exit_current_thread_with_code(0)
}

/// Terminate a faulting user-mode thread from trap context and return the next thread's SP.
pub fn terminate_faulting_user_thread(frame_rsp: usize) -> Option<usize> {
    let cpu = CurrentPlatform::cpu_id();
    let dom = SCHED.with(|s| {
        let cur = s.current_thread_on(cpu);
        if cur.is_user {
            let d = cur.domain;
            if s.mark_current_exited_on(cpu).is_ok() {
                return Some(d);
            }
        }
        None
    })?;
    if dom.0 != 0 {
        EXIT_CODES.with(|codes| {
            if let Some(slot) = codes.get_mut(dom.0 as usize) {
                *slot = -1;
            }
        });
    }
    Some(on_schedule_trap(frame_rsp, false))
}

/// Unmap and zero-scrub stacks (and isolated user address spaces) of exited threads.
pub fn reap_exited_threads() -> usize {
    let mut reaped = 0usize;
    while let Some(tcb) = SCHED.with(|s| s.take_exited()) {
        if tcb.stack_virt_base != 0 && tcb.stack_pages > 0 {
            let stack_base = tcb.stack_virt_base + (GUARD_PAGES as u64) * PAGE_SIZE;
            with_memory(|mem| rollback_stack_pages(mem, stack_base, tcb.stack_pages));
            CurrentPlatform::broadcast_tlb_shootdown();
            domains::release_frames(tcb.owner_domain, tcb.stack_pages);
        }
        if tcb.domain.0 != 0 && !SCHED.with(|s| s.has_domain(tcb.domain)) {
            super::vmm_user::cleanup_domain_shm(tcb.domain);
            ipc_rt::revoke_domain_ipc(tcb.domain);
            domains::destroy_domain_unmanaged(tcb.domain);
        }
        reaped += 1;
    }
    reaped
}

pub fn sched_stats() -> SchedStats {
    SCHED.with(|s| s.stats())
}

pub fn sched_snapshot(out: &mut [Option<ThreadControlBlock>; MAX_THREADS]) -> usize {
    SCHED.with(|s| s.snapshot(out))
}

/// Timer / yield / IPI trap callback registered with the platform.
pub fn on_schedule_trap(current_sp: usize, from_timer: bool) -> usize {
    let cpu = CurrentPlatform::cpu_id();
    let sw = SCHED.with(|s| s.schedule_from_trap_on(cpu, current_sp, from_timer, true));
    if sw.next_kernel_stack_top != 0 {
        CurrentPlatform::set_kernel_stack_top(sw.next_kernel_stack_top);
    }

    if let Some(k_root) = kernel_root_frame() {
        let next_root = domains::domain_root(sw.next_domain).unwrap_or(k_root);
        // SAFETY: `next_root` shares kernel upper-half mappings with `k_root`.
        unsafe {
            CurrentPlatform::switch_address_space(next_root);
        }
    }

    sw.next_sp
}

/// Post-stack-switch hook invoked once hardware `SP` has left the outgoing stack.
pub fn finish_context_switch() {
    let cpu = CurrentPlatform::cpu_id();
    SCHED.with(|s| s.finish_switch_on(cpu));
}
