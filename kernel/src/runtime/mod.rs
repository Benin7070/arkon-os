//! Interrupt-safe kernel runtime wiring memory, domains, priority scheduler, IPC, and console.

mod domains;
mod ipc_rt;
mod tasking;

use core::cell::UnsafeCell;
use core::fmt::{self, Arguments};
use core::sync::atomic::{AtomicBool, Ordering};

use hal::mem::{HhdmOffset, HhdmPhysMemory, PhysFrame};
use hal::{EarlyConsole, Platform};
use mm::{FrameAllocator, FrameStats};

use crate::CurrentPlatform;

pub use domains::{
    create_domain, create_user_domain, destroy_domain, domain_alloc_frame, domain_free_frame,
    domain_info, map_user_image, require_cap,
};
pub use ipc_rt::{
    ipc_close_handle, ipc_create_endpoint, ipc_grant_handle, ipc_recv, ipc_send, ipc_stats,
};
pub use tasking::{
    TIMER_HZ, current_domain, current_thread_id, exit_current_thread, init_idle_thread,
    on_schedule_trap, reap_exited_threads, sched_snapshot, sched_stats, sleep_ms, sleep_ticks,
    spawn_elf_app, spawn_thread, spawn_user_thread, terminate_faulting_user_thread, wait_domain,
};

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

pub struct MemoryRuntime {
    pub hhdm: HhdmOffset,
    pub kernel_root: PhysFrame,
    pub frames: FrameAllocator<HhdmPhysMemory>,
    pub mapper: <CurrentPlatform as Platform>::Mapper,
}

static CONSOLE: IrqLock<Option<<CurrentPlatform as Platform>::Console>> = IrqLock::new(None);
static MEMORY: IrqLock<Option<MemoryRuntime>> = IrqLock::new(None);

pub fn init_console() {
    CONSOLE.with(|slot| {
        let mut c = CurrentPlatform::console();
        c.init();
        *slot = Some(c);
    });
}

pub fn init_memory(
    hhdm: HhdmOffset,
    frames: FrameAllocator<HhdmPhysMemory>,
    mapper: <CurrentPlatform as Platform>::Mapper,
) {
    let kernel_root = CurrentPlatform::current_address_space();
    MEMORY.with(|slot| {
        *slot = Some(MemoryRuntime {
            hhdm,
            kernel_root,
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

pub(super) fn kernel_root_frame() -> Option<PhysFrame> {
    MEMORY.with(|slot| slot.as_ref().map(|m| m.kernel_root))
}
