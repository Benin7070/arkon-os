//! Interrupt-safe kernel runtime wiring memory, domains, priority scheduler, IPC, and console.

mod domains;
mod input;
mod ipc_rt;
mod tasking;
mod vmm_user;

use core::cell::UnsafeCell;
use core::fmt::{self, Arguments};
use core::sync::atomic::{AtomicBool, Ordering};

use fb_console::{FramebufferConsole, FramebufferInfo};
use hal::mem::{HhdmOffset, HhdmPhysMemory, PhysFrame};
use hal::{EarlyConsole, Platform};
use mm::{FrameAllocator, FrameStats};

use crate::CurrentPlatform;

pub use domains::{
    create_domain, create_user_domain, destroy_domain, domain_alloc_frame, domain_free_frame,
    domain_info, map_user_image, require_cap,
};
pub use input::{push_input_bytes, read_input_bytes};
pub use ipc_rt::{
    ipc_close_handle, ipc_create_endpoint, ipc_grant_handle, ipc_recv_opt, ipc_send, ipc_stats,
    shm_create_handle,
};
pub use tasking::{
    TIMER_HZ, block_current_io_locked, current_domain, current_thread_id, exit_current_thread,
    exit_current_thread_with_code, finish_context_switch, init_ap_idle, init_idle_thread,
    on_schedule_trap, reap_exited_threads, sched_snapshot, sched_stats, sleep_ms, sleep_ticks,
    spawn_elf_app, spawn_thread, spawn_user_thread, terminate_faulting_user_thread, wait_domain,
    wake_thread_and_nudge,
};
pub use vmm_user::{mmap_user_pages, munmap_user_pages, shm_map_user, shm_unmap_user};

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

struct ConsoleSink {
    serial: <CurrentPlatform as Platform>::Console,
    fb: Option<FramebufferConsole>,
}

static CONSOLE: IrqLock<Option<ConsoleSink>> = IrqLock::new(None);
static MEMORY: IrqLock<Option<MemoryRuntime>> = IrqLock::new(None);

pub fn init_console() {
    CONSOLE.with(|slot| {
        let mut c = CurrentPlatform::console();
        c.init();
        *slot = Some(ConsoleSink {
            serial: c,
            fb: None,
        });
    });
}

pub fn init_framebuffer(info: FramebufferInfo) -> Option<(usize, usize, u16, usize, usize)> {
    let fb = FramebufferConsole::new(info)?;
    let geom = fb.geometry();
    CONSOLE.with(|slot| {
        if let Some(sink) = slot.as_mut() {
            sink.fb = Some(fb);
        }
    });
    Some(geom)
}

pub fn clear_framebuffer() {
    CONSOLE.with(|slot| {
        if let Some(sink) = slot.as_mut()
            && let Some(fb) = sink.fb.as_mut()
        {
            fb.clear();
        }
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

pub fn try_read_console_byte() -> Option<u8> {
    input::try_pop_input_byte()
}

pub fn drain_serial_input() {
    let mut tmp = [0u8; 32];
    let n = CONSOLE.with(|slot| {
        let Some(sink) = slot.as_mut() else {
            return 0;
        };
        let mut count = 0usize;
        while count < tmp.len() {
            let Some(b) = sink.serial.try_read_byte() else {
                break;
            };
            tmp[count] = b;
            count += 1;
        }
        count
    });
    if n > 0 {
        push_input_bytes(&tmp[..n]);
    }
}

pub fn console_write_byte(byte: u8) {
    CONSOLE.with(|slot| {
        let sink = slot.as_mut().expect("console initialized");
        sink.serial.write_byte(byte);
        if let Some(fb) = sink.fb.as_mut() {
            fb.write_byte(byte);
        }
    });
}

pub fn console_write_bytes(bytes: &[u8]) {
    CONSOLE.with(|slot| {
        let sink = slot.as_mut().expect("console initialized");
        for &b in bytes {
            if b == b'\n' {
                sink.serial.write_byte(b'\r');
                if let Some(fb) = sink.fb.as_mut() {
                    fb.write_byte(b'\r');
                }
            }
            sink.serial.write_byte(b);
            if let Some(fb) = sink.fb.as_mut() {
                fb.write_byte(b);
            }
        }
    });
}

pub fn write_fmt(args: Arguments<'_>) {
    CONSOLE.with(|slot| {
        let sink = slot.as_mut().expect("console initialized");
        let _ = fmt::Write::write_fmt(&mut sink.serial, args);
        if let Some(fb) = sink.fb.as_mut() {
            let _ = fmt::Write::write_fmt(fb, args);
        }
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
