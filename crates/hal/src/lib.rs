#![cfg_attr(not(test), no_std)]

//! Hardware Abstraction Layer (HAL) boundary.
//!
//! Defines architecture-neutral traits and value types. Core OS crates must
//! depend only on this crate (and `core`/`alloc`), never on `arch_*` crates.

pub mod addr;
pub mod block;
pub mod fs_ipc;
pub mod io;
pub mod ipc;
pub mod isolation;
pub mod mem;
pub mod net;
pub mod net_ipc;
pub mod paging;
pub mod syscall;
pub mod task;
pub mod trap;

use core::fmt;
use mem::{FrameSource, PhysFrame, PhysMemory};
use paging::{MapError, PageMapper};
use syscall::SyscallHandler;
use task::{ScheduleTickHandler, TaskEntry};
use trap::FaultHandler;

/// Basic early serial/text output and input interface implemented per architecture.
pub trait EarlyConsole: fmt::Write {
    /// Initialize the underlying console hardware.
    fn init(&mut self);

    /// Write a single raw byte to the console.
    fn write_byte(&mut self, byte: u8);

    /// Non-blocking read of a single byte from the console, if available.
    fn try_read_byte(&mut self) -> Option<u8>;
}

/// Top-level platform contract implemented by each architecture crate.
pub trait Platform {
    /// Early console implementation for this platform.
    type Console: EarlyConsole;
    /// Virtual page-table mapper implementation for this platform.
    type Mapper: PageMapper;

    /// Human-readable architecture identifier (e.g. `"x86_64"`).
    fn arch_name() -> &'static str;

    /// Construct an uninitialized early console handle.
    fn console() -> Self::Console;

    /// Return a mapper bound to the currently active page-table root.
    fn active_page_mapper() -> Self::Mapper;

    /// Initialize CPU descriptors and exception/fault handlers.
    fn init_cpu(fault_handler: FaultHandler);

    /// Initialize user-space syscall instruction entry (`LSTAR`/`STAR`/`FMASK` on x86_64).
    fn init_syscalls(handler: SyscallHandler);

    /// Create an isolated user-domain page-table root sharing only kernel upper-half mappings.
    fn create_user_address_space<M: PhysMemory>(
        alloc: &mut impl FrameSource,
        phys_mem: &M,
    ) -> Result<PhysFrame, MapError>;

    /// Unmap and reclaim all lower-half user pages and page tables under `root`, plus `root` itself.
    fn destroy_user_address_space<M: PhysMemory>(
        root: PhysFrame,
        phys_mem: &M,
        free_frame: &mut dyn FnMut(PhysFrame),
    );

    /// Return the currently active page-table root frame (`CR3` on x86_64).
    fn current_address_space() -> PhysFrame;

    /// Switch the CPU's active page-table root frame if it differs from current.
    ///
    /// # Safety
    /// `root` must be a valid page-table root containing active kernel upper-half mappings.
    unsafe fn switch_address_space(root: PhysFrame);

    /// Update the per-CPU kernel stack top used when transitioning from user mode to kernel mode.
    fn set_kernel_stack_top(stack_top: u64);

    /// Build an initial user-mode (Ring 3 / EL0) trap frame on `kernel_stack_top`.
    ///
    /// # Safety
    /// `kernel_stack_top` must be 16-byte aligned and backed by a valid, writable kernel stack.
    unsafe fn prepare_user_stack(
        kernel_stack_top: usize,
        user_entry: usize,
        user_stack_top: usize,
        arg: usize,
    ) -> usize;

    /// Configure the periodic hardware timer at `hz` and register the preemption/yield handler.
    fn init_timer(hz: u32, tick_handler: ScheduleTickHandler);

    /// Build an initial interrupt/exception frame at `stack_top` for `entry(arg)` and return the new stack pointer.
    ///
    /// # Safety
    /// `stack_top` must be 16-byte aligned and backed by a valid, writable kernel stack.
    unsafe fn prepare_task_stack(stack_top: usize, entry: TaskEntry, arg: usize) -> usize;

    /// Trigger a cooperative context-switch trap (`yield`).
    fn yield_now();

    /// Enable maskable hardware interrupts.
    fn enable_interrupts();

    /// Disable maskable hardware interrupts.
    fn disable_interrupts();

    /// Return whether maskable hardware interrupts are currently enabled.
    fn interrupts_enabled() -> bool;

    /// Execute `f` with interrupts disabled, restoring the previous interrupt state afterward.
    fn without_interrupts<R>(f: impl FnOnce() -> R) -> R {
        let was_enabled = Self::interrupts_enabled();
        if was_enabled {
            Self::disable_interrupts();
        }
        let res = f();
        if was_enabled {
            Self::enable_interrupts();
        }
        res
    }

    /// Trigger a recoverable debug/breakpoint trap for verifying trap handling.
    fn trigger_breakpoint();

    /// Trigger a fatal invalid-instruction fault for verifying fault reporting.
    fn trigger_invalid_opcode() -> !;

    /// Hint to the CPU that we are inside a busy-wait/polling loop.
    fn cpu_relax() {
        core::hint::spin_loop();
    }

    /// Wait efficiently until the next interrupt arrives.
    fn wait_for_interrupt() {
        Self::cpu_relax();
    }

    /// Logical CPU index (`0..MAX_CPUS`) of the calling processor core.
    fn cpu_id() -> usize {
        0
    }

    /// Number of currently online processor cores (`1..=MAX_CPUS`).
    fn cpu_count() -> usize {
        1
    }

    /// Register the post-stack-switch callback used to safely re-enqueue outgoing SMP threads.
    fn register_post_switch_handler(_handler: task::PostSwitchHandler) {}

    /// Register a hardware IRQ vector handler (`irq` index mapped to controller line/pin).
    fn register_irq_handler(_irq: u8, _handler: fn(u8)) {}

    /// Route and unmask a hardware IRQ line (`irq`) for delivery to online CPUs.
    fn unmask_irq(_irq: u8) {}

    /// Send an inter-processor interrupt to wake a remote core for rescheduling.
    fn send_reschedule_ipi(_target_cpu: usize) {}

    /// Broadcast a TLB shootdown IPI so remote cores reload stale virtual mappings.
    fn broadcast_tlb_shootdown() {}

    /// Attempt to power off the machine/VM cleanly, falling back to [`Self::halt_forever`].
    fn shutdown() -> ! {
        Self::halt_forever()
    }

    /// Halt the current CPU permanently.
    fn halt_forever() -> !;
}
