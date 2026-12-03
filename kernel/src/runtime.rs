//! Interrupt-safe kernel runtime wiring memory, priority thread scheduler, isolation, and console.

use core::cell::UnsafeCell;
use core::fmt::{self, Arguments};
use core::sync::atomic::{AtomicBool, Ordering};

use hal::addr::{PAGE_SIZE, VirtAddr};
use hal::isolation::{Cap, CapSet, DomainId, IsolationError};
use hal::mem::{HhdmOffset, HhdmPhysMemory, PhysFrame};
use hal::paging::{PageFlags, PageMapper};
use hal::task::{Priority, TaskEntry, ThreadId, WaitReason};
use hal::{EarlyConsole, Platform};
use mm::{FrameAllocator, FrameStats};
use sched::{DomainInfo, DomainTable, MAX_THREADS, SchedStats, Scheduler, ThreadControlBlock};

use crate::CurrentPlatform;

pub const TIMER_HZ: u32 = 100;
const TASK_STACK_BASE: u64 = 0xffff_ff80_1000_0000;
const GUARD_PAGES: usize = 1;
const STACK_PAGES: usize = 4; // 16 KiB per thread + 4 KiB unmapped guard page
const SLOT_STRIDE: u64 = ((GUARD_PAGES + STACK_PAGES) as u64) * PAGE_SIZE;
const IDLE_STACK_SIZE: usize = 8192;

pub struct IrqLock<T> {
    locked: AtomicBool,
    inner: UnsafeCell<T>,
}

// SAFETY: `locked` with interrupts disabled serializes all access to `inner`.
unsafe impl<T: Send> Sync for IrqLock<T> {}

impl<T> IrqLock<T> {
    pub const fn new(value: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(value),
        }
    }

    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        CurrentPlatform::without_interrupts(|| {
            while self
                .locked
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                CurrentPlatform::cpu_relax();
            }
            // SAFETY: exclusive access while `locked == true` and interrupts are masked.
            let res = f(unsafe { &mut *self.inner.get() });
            self.locked.store(false, Ordering::Release);
            res
        })
    }
}

#[repr(C, align(16))]
struct IdleStack([u8; IDLE_STACK_SIZE]);
struct SyncIdleStack(UnsafeCell<IdleStack>);
// SAFETY: accessed once during single-core init and exclusively by thread#0 (`idle`).
unsafe impl Sync for SyncIdleStack {}

static IDLE_STACK: SyncIdleStack = SyncIdleStack(UnsafeCell::new(IdleStack([0; IDLE_STACK_SIZE])));

pub struct MemoryRuntime {
    pub hhdm: HhdmOffset,
    pub frames: FrameAllocator<HhdmPhysMemory>,
    pub mapper: <CurrentPlatform as Platform>::Mapper,
}

static CONSOLE: IrqLock<Option<<CurrentPlatform as Platform>::Console>> = IrqLock::new(None);
static MEMORY: IrqLock<Option<MemoryRuntime>> = IrqLock::new(None);
static SCHED: IrqLock<Scheduler> = IrqLock::new(Scheduler::new());
static DOMAINS: IrqLock<DomainTable> = IrqLock::new(DomainTable::new());

extern "C" fn idle_thread_entry(_arg: usize) -> ! {
    loop {
        CurrentPlatform::wait_for_interrupt();
    }
}

pub fn init_console() {
    CONSOLE.with(|slot| {
        let mut c = CurrentPlatform::console();
        c.init();
        *slot = Some(c);
    });
}

pub fn init_idle_thread() {
    let stack_top = (IDLE_STACK.0.get() as usize) + IDLE_STACK_SIZE;
    // SAFETY: `IDLE_STACK` is static, 16-byte aligned, writable, and reserved for `idle`.
    let saved_sp = unsafe { CurrentPlatform::prepare_task_stack(stack_top, idle_thread_entry, 0) };
    SCHED.with(|s| s.init_idle(saved_sp));
}

pub fn init_memory(
    hhdm: HhdmOffset,
    frames: FrameAllocator<HhdmPhysMemory>,
    mapper: <CurrentPlatform as Platform>::Mapper,
) {
    MEMORY.with(|slot| {
        *slot = Some(MemoryRuntime {
            hhdm,
            frames,
            mapper,
        });
    });
}

pub fn with_console<R>(f: impl FnOnce(&mut <CurrentPlatform as Platform>::Console) -> R) -> R {
    CONSOLE.with(|slot| {
        let console = slot.as_mut().expect("console initialized");
        f(console)
    })
}

pub fn write_fmt(args: Arguments<'_>) {
    with_console(|c| {
        let _ = fmt::Write::write_fmt(c, args);
    });
}

#[macro_export]
macro_rules! kprint {
    ($($arg:tt)*) => {
        $crate::runtime::write_fmt(format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! kprintln {
    () => {
        $crate::runtime::write_fmt(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::runtime::write_fmt(format_args!("{}\n", format_args!($($arg)*)))
    };
}

pub fn with_memory<R>(f: impl FnOnce(&mut MemoryRuntime) -> R) -> Option<R> {
    MEMORY.with(|slot| slot.as_mut().map(f))
}

pub fn frame_stats() -> Option<FrameStats> {
    with_memory(|m| m.frames.stats())
}

pub fn current_domain() -> DomainId {
    SCHED.with(|s| s.current_thread().domain)
}

pub fn current_thread_id() -> ThreadId {
    SCHED.with(|s| s.current_thread().id)
}

pub fn require_cap(cap: Cap) -> Result<(), IsolationError> {
    let domain = current_domain();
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

pub fn domain_info(domain: DomainId) -> Option<DomainInfo> {
    DOMAINS.with(|d| d.get(domain).copied())
}

pub fn destroy_domain(domain: DomainId) -> Result<(), IsolationError> {
    require_cap(Cap::TaskControl)?;
    DOMAINS.with(|d| d.destroy_domain(domain))
}

/// Allocate a zeroed 4 KiB frame charged to the current thread's domain capability & quota.
pub fn domain_alloc_frame() -> Result<PhysFrame, &'static str> {
    let domain = current_domain();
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
    let domain = current_domain();
    let freed = with_memory(|m| m.frames.dealloc_frame(frame).is_ok()).unwrap_or(false);
    if freed {
        DOMAINS.with(|d| d.release_frames(domain, 1));
    }
    freed
}

/// Block the current thread for `ticks` timer interrupts, yielding the CPU immediately.
pub fn sleep_ticks(ticks: u64) {
    let ok = SCHED.with(|s| s.block_current(WaitReason::Timer, Some(ticks)).is_ok());
    if ok {
        CurrentPlatform::yield_now();
    }
}

/// Sleep for approximately `ms` milliseconds using the kernel timer.
pub fn sleep_ms(ms: u64) {
    let ticks = (ms.saturating_mul(TIMER_HZ as u64)).div_ceil(1000).max(1);
    sleep_ticks(ticks);
}

/// Spawn a new thread inside `target_domain` with a guard-paged 16 KiB kernel stack.
pub fn spawn_thread(
    name: &'static str,
    target_domain: DomainId,
    priority: Priority,
    entry: TaskEntry,
    arg: usize,
) -> Result<ThreadId, &'static str> {
    require_cap(Cap::TaskControl).map_err(|_| "missing TaskControl capability")?;
    if priority == Priority::Idle {
        return Err("cannot spawn thread in Idle band");
    }
    if DOMAINS.with(|d| d.get(target_domain).is_none()) {
        return Err("invalid target domain");
    }

    let caller_domain = current_domain();
    DOMAINS
        .with(|d| d.charge_frames(caller_domain, STACK_PAGES))
        .map_err(|_| "caller domain lacks MemAlloc or quota for thread stack")?;

    let Some(slot_idx) = SCHED.with(|s| s.first_free_slot()) else {
        DOMAINS.with(|d| d.release_frames(caller_domain, STACK_PAGES));
        return Err("scheduler thread table full");
    };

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
        DOMAINS.with(|d| d.release_frames(caller_domain, STACK_PAGES));
        return Err("failed to map guard-paged thread stack");
    }

    // SAFETY: `[stack_base, stack_top)` is mapped RW/NX and 16-byte aligned.
    let saved_sp = unsafe { CurrentPlatform::prepare_task_stack(stack_top as usize, entry, arg) };

    SCHED.with(|s| {
        s.insert_at_slot(
            slot_idx,
            name,
            target_domain,
            caller_domain,
            priority,
            saved_sp,
            guard_base,
            STACK_PAGES,
        )
        .map_err(|_| "scheduler slot race")
    })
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

/// Mark the current thread exited and yield until the scheduler switches away.
pub fn exit_current_thread() -> ! {
    SCHED.with(|s| {
        let _ = s.mark_current_exited();
    });
    loop {
        CurrentPlatform::yield_now();
        CurrentPlatform::wait_for_interrupt();
    }
}

/// Unmap and zero-scrub stacks of any exited threads, freeing their frames and quotas.
pub fn reap_exited_threads() -> usize {
    let mut reaped = 0usize;
    while let Some(tcb) = SCHED.with(|s| s.take_exited()) {
        if tcb.stack_virt_base != 0 && tcb.stack_pages > 0 {
            let stack_base = tcb.stack_virt_base + (GUARD_PAGES as u64) * PAGE_SIZE;
            with_memory(|mem| rollback_stack_pages(mem, stack_base, tcb.stack_pages));
            DOMAINS.with(|d| d.release_frames(tcb.owner_domain, tcb.stack_pages));
        }
        if tcb.domain.0 != 0 && !SCHED.with(|s| s.has_domain(tcb.domain)) {
            DOMAINS.with(|d| {
                let _ = d.destroy_domain(tcb.domain);
            });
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

/// Timer / yield trap callback registered with [`Platform::init_timer`].
pub fn on_schedule_trap(current_sp: usize, from_timer: bool) -> usize {
    SCHED.with(|s| s.schedule_from_trap(current_sp, from_timer))
}
